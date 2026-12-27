//! Incremental, bounded Ogg/Opus decoding. libopus downmixes and decodes directly
//! to 16 kHz mono; no FFmpeg, PyAV or external resampler is needed.
use anyhow::{bail, ensure, Context, Result};
use opus::{Channels, Decoder};

pub const SAMPLE_RATE: usize = 16_000;
pub const MAX_AUDIO_BYTES: usize = 8 * 1024 * 1024;
const MAX_PACKET: usize = 65_536;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = (value << 1)
                ^ if value & 0x80000000 != 0 {
                    0x04c11db7
                } else {
                    0
                };
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
}

const CRC_TABLE: [u32; 256] = crc_table();

fn crc(page: &[u8]) -> u32 {
    page.iter().enumerate().fold(0u32, |crc, (i, &value)| {
        let value = if (22..26).contains(&i) { 0 } else { value };
        (crc << 8) ^ CRC_TABLE[((crc >> 24) as u8 ^ value) as usize]
    })
}

#[derive(Default)]
pub struct OggOpusDecoder {
    buffer: Vec<u8>,
    packet: Vec<u8>,
    serial: Option<u32>,
    sequence: u32,
    headers: u8,
    decoder: Option<Decoder>,
    skip: usize,
    gain: f32,
    ended: bool,
    finished: bool,
    samples: usize,
}

impl OggOpusDecoder {
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        ensure!(
            !self.finished && data.len() <= MAX_AUDIO_BYTES,
            "invalid Ogg input"
        );
        self.buffer.extend_from_slice(data);
        let mut output = Vec::new();
        let mut offset = 0;
        while self.buffer.len() - offset >= 27 {
            let page = &self.buffer[offset..];
            ensure!(
                !self.ended && &page[..5] == b"OggS\0",
                "invalid or chained Ogg stream"
            );
            let count = usize::from(page[26]);
            if page.len() < 27 + count {
                break;
            }
            let size = 27
                + count
                + page[27..27 + count]
                    .iter()
                    .map(|&x| usize::from(x))
                    .sum::<usize>();
            if page.len() < size {
                break;
            }
            // Keep a single complete page while mutating the decoder. The
            // maximum Ogg page size is bounded by its 255 lacing entries.
            let page = self.buffer[offset..offset + size].to_vec();
            self.page(&page, &mut output)?;
            offset += size;
        }
        self.buffer.drain(..offset);
        ensure!(self.buffer.len() <= 65_307, "oversized incomplete Ogg page");
        Ok(output)
    }

    fn page(&mut self, page: &[u8], output: &mut Vec<f32>) -> Result<()> {
        ensure!(
            crc(page) == u32::from_le_bytes(page[22..26].try_into()?),
            "Ogg checksum mismatch"
        );
        let flags = page[5];
        ensure!(flags & !7 == 0, "invalid Ogg flags");
        let serial = u32::from_le_bytes(page[14..18].try_into()?);
        let sequence = u32::from_le_bytes(page[18..22].try_into()?);
        if self.serial.is_none() {
            ensure!(flags & 3 == 2, "missing Ogg beginning of stream");
            self.serial = Some(serial);
        } else {
            ensure!(flags & 2 == 0, "unexpected Ogg beginning of stream");
        }
        ensure!(
            self.serial == Some(serial) && sequence == self.sequence,
            "discontinuous Ogg stream"
        );
        ensure!(
            (flags & 1 != 0) != self.packet.is_empty(),
            "invalid Ogg packet continuation"
        );
        self.sequence = self.sequence.wrapping_add(1);
        let count = usize::from(page[26]);
        let mut position = 27 + count;
        for &length in &page[27..27 + count] {
            let length = usize::from(length);
            self.packet
                .extend_from_slice(&page[position..position + length]);
            position += length;
            ensure!(self.packet.len() <= MAX_PACKET, "oversized Opus packet");
            if length < 255 {
                let packet = std::mem::take(&mut self.packet);
                self.decode_packet(&packet, output)?;
            }
        }
        self.ended = flags & 4 != 0;
        ensure!(
            !self.ended || self.packet.is_empty(),
            "unfinished final Ogg packet"
        );
        Ok(())
    }

    fn decode_packet(&mut self, packet: &[u8], output: &mut Vec<f32>) -> Result<()> {
        match self.headers {
            0 => {
                ensure!(
                    packet.len() == 19
                        && &packet[..9] == b"OpusHead\x01"
                        && matches!(packet[9], 1 | 2)
                        && packet[18] == 0,
                    "expected mono/stereo Opus mapping family 0"
                );
                self.skip = usize::from(u16::from_le_bytes([packet[10], packet[11]])).div_ceil(3);
                let gain = i16::from_le_bytes([packet[16], packet[17]]);
                self.gain = 10f32.powf(f32::from(gain) / (256.0 * 20.0));
                self.decoder = Some(
                    Decoder::new(SAMPLE_RATE as u32, Channels::Mono)
                        .context("create Opus decoder")?,
                );
                self.headers = 1;
            }
            1 => {
                ensure!(packet.starts_with(b"OpusTags"), "missing OpusTags");
                self.headers = 2;
            }
            _ => {
                woom_audio::packet_samples(packet).context("invalid Opus packet")?;
                let mut pcm = [0f32; 1920]; // 120 ms, maximum Opus packet duration
                let count = self
                    .decoder
                    .as_mut()
                    .context("missing Opus decoder")?
                    .decode_float(packet, &mut pcm, false)
                    .context("decode Opus")?;
                let skipped = self.skip.min(count);
                self.skip -= skipped;
                output.extend(pcm[skipped..count].iter().map(|x| x * self.gain));
                self.samples += count - skipped;
            }
        }
        Ok(())
    }

    pub fn duration_ms(&self) -> usize {
        self.samples * 1000 / SAMPLE_RATE
    }

    pub fn finish(&mut self) -> Result<()> {
        ensure!(
            !self.finished
                && self.ended
                && self.buffer.is_empty()
                && self.packet.is_empty()
                && self.headers == 2
                && self.samples > 0,
            "empty or unfinished Ogg audio"
        );
        self.finished = true;
        Ok(())
    }
}

pub fn decode_ogg(data: &[u8], max_seconds: usize) -> Result<Vec<f32>> {
    ensure!(data.len() <= MAX_AUDIO_BYTES, "audio exceeds size limit");
    let mut decoder = OggOpusDecoder::default();
    let mut samples = Vec::new();
    for data in data.chunks(65_536) {
        samples.extend(decoder.feed(data)?);
        if samples.len() > max_seconds * SAMPLE_RATE {
            bail!("audio exceeds duration limit");
        }
    }
    decoder.finish()?;
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    const AUDIO: &[u8] = include_bytes!("../../../tests/fixtures/audio/tone.ogg");

    #[test]
    fn fragmented_stereo_opus_decodes_to_the_same_mono_samples() {
        let expected = decode_ogg(AUDIO, 30).unwrap();
        let mut decoder = OggOpusDecoder::default();
        let mut actual = Vec::new();
        for chunk in AUDIO.chunks(17) {
            actual.extend(decoder.feed(chunk).unwrap());
        }
        decoder.finish().unwrap();
        assert_eq!(expected, actual);
        assert_eq!(expected.len(), 9816);
        let rms = (expected.iter().map(|x| x * x).sum::<f32>() / expected.len() as f32).sqrt();
        assert!((0.04..0.1).contains(&rms), "RMS: {rms}");
        assert!(decoder.feed(AUDIO).is_err());
        assert!(decoder.finish().is_err());
    }

    #[test]
    fn rejects_corruption_truncation_chaining_and_excessive_duration() {
        let mut corrupt = AUDIO.to_vec();
        *corrupt.last_mut().unwrap() ^= 1;
        for data in [
            b"RIFF".to_vec(),
            AUDIO[..AUDIO.len() - 1].to_vec(),
            corrupt,
            [AUDIO, AUDIO].concat(),
        ] {
            assert!(decode_ogg(&data, 30).is_err());
        }
        assert!(decode_ogg(AUDIO, 0).is_err());
    }
}
