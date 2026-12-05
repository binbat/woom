//! Ogg/Opus framing only: no codec, resampler, native library or subprocess.

use std::io::{self, Cursor};

use ogg::writing::{PacketWriteEndInfo, PacketWriter};

pub const SAMPLE_RATE: u32 = 48_000;
pub const MIME_TYPE: &str = "audio/ogg";
const SERIAL: u32 = 0x574f4f4d;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Packet duration in the fixed 48 kHz Opus clock (RFC 6716 section 3.1).
pub fn packet_samples(packet: &[u8]) -> io::Result<u32> {
    let toc = *packet.first().ok_or_else(|| invalid("empty Opus packet"))?;
    let frame = if toc & 0x80 != 0 {
        120 << ((toc >> 3) & 3)
    } else if toc & 0x60 == 0x60 {
        if toc & 0x08 != 0 {
            960
        } else {
            480
        }
    } else {
        [480, 960, 1920, 2880][((toc >> 3) & 3) as usize]
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(
            *packet
                .get(1)
                .ok_or_else(|| invalid("truncated Opus packet"))?
                & 0x3f,
        ),
    };
    let samples = frame * count;
    if count == 0 || samples > 5760 {
        return Err(invalid("invalid Opus packet duration"));
    }
    Ok(samples)
}

#[derive(Clone, Debug)]
pub struct OpusHead {
    pub channels: u8,
    pub pre_skip: u16,
    pub input_sample_rate: u32,
    pub output_gain: i16,
}

impl Default for OpusHead {
    fn default() -> Self {
        Self {
            channels: 1,
            pre_skip: 0,
            input_sample_rate: SAMPLE_RATE,
            output_gain: 0,
        }
    }
}

impl OpusHead {
    fn encode(&self) -> io::Result<Vec<u8>> {
        if !(1..=2).contains(&self.channels) {
            return Err(invalid(
                "only mono/stereo Opus mapping family 0 is supported",
            ));
        }
        let mut bytes = b"OpusHead\x01".to_vec();
        bytes.push(self.channels);
        bytes.extend_from_slice(&self.pre_skip.to_le_bytes());
        bytes.extend_from_slice(&self.input_sample_rate.to_le_bytes());
        bytes.extend_from_slice(&self.output_gain.to_le_bytes());
        bytes.push(0); // mapping family 0
        Ok(bytes)
    }
}

/// One continuous logical stream. Holds one packet so finish can mark the
/// actual last packet EOS, including when the stream ends between WS frames.
pub struct OggStream {
    writer: PacketWriter<'static, Vec<u8>>,
    pending: Option<Vec<u8>>,
    granule: u64,
}

impl OggStream {
    pub fn new(head: &OpusHead) -> io::Result<Self> {
        let mut writer = PacketWriter::new(Vec::new());
        writer.write_packet(head.encode()?, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        let vendor = b"WOOM";
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        writer.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self {
            writer,
            pending: None,
            granule: 0,
        })
    }

    pub fn push(&mut self, packet: &[u8]) -> io::Result<()> {
        packet_samples(packet)?;
        self.write_pending(false)?;
        self.pending = Some(packet.to_vec());
        Ok(())
    }

    fn write_pending(&mut self, last: bool) -> io::Result<()> {
        if let Some(packet) = self.pending.take() {
            self.granule += u64::from(packet_samples(&packet)?);
            self.writer.write_packet(
                packet,
                SERIAL,
                if last {
                    PacketWriteEndInfo::EndStream
                } else {
                    PacketWriteEndInfo::EndPage
                },
                self.granule,
            )?;
        }
        Ok(())
    }

    /// Bytes since the previous drain, suitable for concatenating WS frames.
    pub fn drain(&mut self) -> Vec<u8> {
        std::mem::take(self.writer.inner_mut())
    }

    pub fn finish(mut self) -> io::Result<Vec<u8>> {
        self.write_pending(true)?;
        Ok(self.drain())
    }
}

pub fn mux_packets<'a>(
    head: &OpusHead,
    packets: impl IntoIterator<Item = &'a [u8]>,
) -> io::Result<Vec<u8>> {
    let mut stream = OggStream::new(head)?;
    for packet in packets {
        stream.push(packet)?;
    }
    stream.finish()
}

/// Validate CRCs, headers, EOS and duration before submitting hosted requests.
/// This does not decode audio. A single mono/stereo logical stream is accepted.
pub fn validate_ogg(bytes: &[u8], max_seconds: u32) -> io::Result<u64> {
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(invalid("Ogg audio exceeds 8 MiB"));
    }
    let mut reader = ogg::reading::PacketReader::new(Cursor::new(bytes));
    let mut next = || {
        reader
            .read_packet()
            .map_err(|_| invalid("invalid Ogg stream"))?
            .ok_or_else(|| invalid("incomplete Ogg stream"))
    };
    let head = next()?;
    if head.data.len() != 19
        || &head.data[..9] != b"OpusHead\x01"
        || !(1..=2).contains(&head.data[9])
        || head.data[18] != 0
        || !head.first_in_stream()
    {
        return Err(invalid("expected Ogg/Opus mapping family 0"));
    }
    let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]) as u64;
    let serial = head.stream_serial();
    let tags = next()?;
    if !tags.data.starts_with(b"OpusTags") || tags.stream_serial() != serial {
        return Err(invalid("missing OpusTags"));
    }
    let mut samples = 0u64;
    let mut ended = false;
    while let Some(packet) = reader
        .read_packet()
        .map_err(|_| invalid("invalid Ogg stream"))?
    {
        if ended || packet.stream_serial() != serial || packet.first_in_stream() {
            return Err(invalid("multiple Ogg streams are not supported"));
        }
        samples += u64::from(packet_samples(&packet.data)?);
        if samples.saturating_sub(pre_skip) > u64::from(max_seconds) * u64::from(SAMPLE_RATE) {
            return Err(invalid("Ogg audio exceeds duration limit"));
        }
        ended = packet.last_in_stream();
    }
    if !ended || samples <= pre_skip {
        return Err(invalid("empty or unfinished Ogg audio"));
    }
    Ok(samples - pre_skip)
}

/// Bounded packet buffer for corrections and independently decodable ASR chunks.
/// Retains 80 ms of decoder preroll at cuts, marked as pre-skip in the next file.
pub struct OpusBuffer {
    packets: std::collections::VecDeque<Vec<u8>>,
    samples: u64,
    pre_skip: u64,
    head: OpusHead,
    max_samples: u64,
}

impl OpusBuffer {
    pub fn new(head: OpusHead, max_seconds: u32) -> Self {
        Self {
            pre_skip: u64::from(head.pre_skip),
            head,
            packets: Default::default(),
            samples: 0,
            max_samples: u64::from(max_seconds) * u64::from(SAMPLE_RATE),
        }
    }

    pub fn push(&mut self, packet: &[u8]) -> io::Result<()> {
        self.samples += u64::from(packet_samples(packet)?);
        self.packets.push_back(packet.to_vec());
        while self.samples > self.max_samples + self.pre_skip {
            let packet = self.packets.pop_front().expect("nonempty audio buffer");
            let removed = u64::from(packet_samples(&packet)?);
            self.samples -= removed;
            self.pre_skip = self.pre_skip.saturating_sub(removed);
        }
        Ok(())
    }

    pub fn samples(&self) -> u64 {
        self.samples.saturating_sub(self.pre_skip)
    }

    pub fn snapshot(&self) -> io::Result<Vec<u8>> {
        if self.samples() == 0 {
            return Ok(Vec::new());
        }
        let mut head = self.head.clone();
        head.pre_skip =
            u16::try_from(self.pre_skip).map_err(|_| invalid("Opus pre-skip is too large"))?;
        mux_packets(&head, self.packets.iter().map(Vec::as_slice))
    }

    pub fn take(&mut self) -> io::Result<Vec<u8>> {
        let bytes = self.snapshot()?;
        let mut retained = 0;
        let keep = self
            .packets
            .iter()
            .rev()
            .take_while(|packet| {
                if retained >= 3840 {
                    return false;
                }
                retained += u64::from(packet_samples(packet).expect("validated packet"));
                true
            })
            .count();
        self.packets.drain(..self.packets.len() - keep);
        self.samples = retained;
        self.pre_skip = retained;
        Ok(bytes)
    }

    pub fn clear(&mut self) {
        self.packets.clear();
        self.samples = 0;
        self.pre_skip = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_packets_across_streaming_frames_and_marks_eos() {
        let packets: [&[u8]; 3] = [&[0xf8, 0xff, 0xfe], &[0x78, 1, 2], &[0x00, 3, 4]];
        let mut stream = OggStream::new(&OpusHead::default()).unwrap();
        let mut bytes = Vec::new();
        for packet in packets {
            stream.push(packet).unwrap();
            bytes.extend(stream.drain());
        }
        bytes.extend(stream.finish().unwrap());
        assert_eq!(validate_ogg(&bytes, 1).unwrap(), 2400);
        let mut reader = ogg::reading::PacketReader::new(Cursor::new(bytes));
        reader.read_packet().unwrap();
        reader.read_packet().unwrap();
        for (i, expected) in packets.iter().enumerate() {
            let packet = reader.read_packet().unwrap().unwrap();
            assert_eq!(&packet.data, expected);
            assert_eq!(packet.last_in_stream(), i == 2);
        }
    }

    #[test]
    fn rejects_corruption_truncation_and_duration_overflow() {
        let bytes = mux_packets(&OpusHead::default(), [&[0xf8, 0xff, 0xfe][..]]).unwrap();
        assert!(validate_ogg(&bytes, 0).is_err());
        assert!(validate_ogg(&bytes[..bytes.len() - 1], 1).is_err());
        let mut corrupt = bytes.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(validate_ogg(&corrupt, 1).is_err());
        assert!(packet_samples(&[3, 0]).is_err());
        assert!(packet_samples(&[0x1b, 63]).is_err());
    }
}
