//! Extract the original Opus packets from Live777 audio-only fMP4 fragments.
//! ISO BMFF parsing is delegated to mp4-atom; audio is never decoded here.

use std::io::Cursor;

use mp4_atom::{Atom, Codec, Decode, Header, Mdhd, Moof, Moov, Mvex, Stsd, Tkhd};
use woom_audio::OpusHead;

type Result<T> = std::result::Result<T, String>;

struct BoxRef<'a> {
    start: usize,
    body_start: usize,
    end: usize,
    kind: mp4_atom::FourCC,
    bytes: &'a [u8],
}

impl<'a> BoxRef<'a> {
    fn body(&self) -> &'a [u8] {
        &self.bytes[self.body_start - self.start..]
    }
}

fn child(bytes: &[u8], kind: mp4_atom::FourCC) -> Result<BoxRef<'_>> {
    boxes(bytes)?
        .into_iter()
        .find(|atom| atom.kind == kind)
        .ok_or_else(|| format!("recording is missing {kind}"))
}

fn boxes(bytes: &[u8]) -> Result<Vec<BoxRef<'_>>> {
    let mut output = Vec::new();
    let mut cursor = Cursor::new(bytes);
    while (cursor.position() as usize) < bytes.len() {
        let start = cursor.position() as usize;
        let header = Header::decode(&mut cursor).map_err(|_| "invalid recording MP4 box")?;
        let body_start = cursor.position() as usize;
        let end = body_start
            .checked_add(header.size.unwrap_or(bytes.len() - body_start))
            .filter(|end| *end <= bytes.len())
            .ok_or("truncated recording MP4 box")?;
        output.push(BoxRef {
            start,
            body_start,
            end,
            kind: header.kind,
            bytes: &bytes[start..end],
        });
        cursor.set_position(end as u64);
    }
    Ok(output)
}

pub struct RecordingAudio {
    pub head: OpusHead,
    track_id: u32,
    default_size: u32,
    timescale: u32,
    default_duration: u32,
}

impl RecordingAudio {
    pub fn new(init: &[u8]) -> Result<Self> {
        let atoms = boxes(init)?;
        let moov = atoms
            .iter()
            .find(|atom| atom.kind == Moov::KIND)
            .ok_or("recording initialization has no moov")?;
        // Read only the boxes needed for Opus extraction. Older Live777
        // recorders pad smhd beyond its standard size; decoding the entire
        // moov would reject otherwise usable audio because of that padding.
        let children = boxes(&moov.bytes[moov.body_start - moov.start..])?;
        let tracks = children
            .iter()
            .filter(|atom| atom.kind == mp4_atom::Trak::KIND)
            .collect::<Vec<_>>();
        if tracks.len() != 1 {
            return Err("expected an audio-only recording track".into());
        }
        let track = tracks[0];
        let body = &track.bytes[track.body_start - track.start..];
        let tkhd = child(body, Tkhd::KIND)?;
        let tkhd = Tkhd::decode(&mut Cursor::new(tkhd.bytes))
            .map_err(|_| "invalid recording track header")?;
        let mdia = child(body, mp4_atom::Mdia::KIND)?;
        let mdhd = child(mdia.body(), Mdhd::KIND)?;
        let timescale = Mdhd::decode(&mut Cursor::new(mdhd.bytes))
            .map_err(|_| "invalid recording timescale")?
            .timescale;
        if timescale == 0 {
            return Err("invalid recording timescale".into());
        }
        let minf = child(mdia.body(), mp4_atom::Minf::KIND)?;
        let stbl = child(minf.body(), mp4_atom::Stbl::KIND)?;
        let stsd = child(stbl.body(), Stsd::KIND)?;
        let stsd = Stsd::decode(&mut Cursor::new(stsd.bytes))
            .map_err(|error| format!("invalid Opus recording description: {error}"))?;
        let codecs = &stsd.codecs;
        let Some(Codec::Opus(opus)) = codecs.first().filter(|_| codecs.len() == 1) else {
            return Err("recording audio must use Opus".into());
        };
        if opus.dops.channel_mapping.is_some() || !(1..=2).contains(&opus.dops.output_channel_count)
        {
            return Err("recording Opus channel mapping is unsupported".into());
        }
        let mut default_size = 0;
        let mut default_duration = 0;
        if let Some(mvex) = children.iter().find(|atom| atom.kind == Mvex::KIND) {
            let mvex = Mvex::decode(&mut Cursor::new(mvex.bytes))
                .map_err(|_| "invalid recording sample defaults")?;
            default_duration = mvex
                .trex
                .iter()
                .find(|trex| trex.track_id == tkhd.track_id)
                .map_or(0, |trex| trex.default_sample_duration);
            default_size = mvex
                .trex
                .iter()
                .find(|trex| trex.track_id == tkhd.track_id)
                .map_or(0, |trex| trex.default_sample_size);
        }
        Ok(Self {
            // Mapping family 0 permits mono output from either mono or stereo
            // packets: libopus downmixes on the receiving side, without re-encoding.
            head: OpusHead {
                channels: 1,
                pre_skip: opus.dops.pre_skip,
                input_sample_rate: opus.dops.input_sample_rate,
                output_gain: opus.dops.output_gain,
            },
            track_id: tkhd.track_id,
            default_size,
            timescale,
            default_duration,
        })
    }

    #[cfg(test)]
    pub fn packets<'a>(&self, fragment: &'a [u8]) -> Result<Vec<&'a [u8]>> {
        Ok(self
            .timed_packets(fragment)?
            .into_iter()
            .map(|(_, p)| p)
            .collect())
    }

    /// Decode timestamps stay in the original track clock, including RTP/DTX gaps.
    pub fn timed_packets<'a>(&self, fragment: &'a [u8]) -> Result<Vec<(u64, &'a [u8])>> {
        let atoms = boxes(fragment)?;
        let mut packets = Vec::new();
        for atom in atoms.iter().filter(|atom| atom.kind == Moof::KIND) {
            let moof = Moof::decode(&mut Cursor::new(atom.bytes))
                .map_err(|_| "invalid recording audio fragment")?;
            if moof.traf.len() != 1 {
                return Err("expected a single audio fragment track".into());
            }
            let traf = &moof.traf[0];
            if traf.tfhd.track_id != self.track_id || traf.tfhd.base_data_offset.is_some() {
                return Err("unsupported recording fragment track or absolute offset".into());
            }
            if traf.senc.is_some() {
                return Err("encrypted recording audio is unsupported".into());
            }
            let mut timestamp = traf
                .tfdt
                .as_ref()
                .ok_or("recording fragment timestamp is missing")?
                .base_media_decode_time;
            let mut offset = None;
            for run in &traf.trun {
                if let Some(relative) = run.data_offset {
                    offset = atom.start.checked_add_signed(relative as isize);
                }
                let mut position = offset.ok_or("recording audio data offset is missing")?;
                for sample in run.samples.iter() {
                    let size = sample
                        .size
                        .or(traf.tfhd.default_sample_size)
                        .unwrap_or(self.default_size) as usize;
                    if size == 0 {
                        return Err("recording audio sample is empty".into());
                    }
                    let end = position
                        .checked_add(size)
                        .ok_or("invalid audio sample size")?;
                    if !atoms.iter().any(|data| {
                        data.kind == mp4_atom::Mdat::KIND
                            && position >= data.body_start
                            && end <= data.end
                    }) {
                        return Err("recording audio sample is outside mdat".into());
                    }
                    let packet = &fragment[position..end];
                    woom_audio::packet_samples(packet)
                        .map_err(|_| "invalid recorded Opus packet")?;
                    let start = (u128::from(timestamp) * 48_000 / u128::from(self.timescale))
                        .try_into()
                        .map_err(|_| "recording timestamp overflow")?;
                    packets.push((start, packet));
                    let duration = sample
                        .duration
                        .or(traf.tfhd.default_sample_duration)
                        .filter(|d| *d > 0)
                        .unwrap_or(self.default_duration);
                    let duration = if duration == 0 {
                        u64::from(
                            woom_audio::packet_samples(packet)
                                .map_err(|_| "invalid Opus duration")?,
                        ) * u64::from(self.timescale)
                            / 48_000
                    } else {
                        u64::from(duration)
                    };
                    timestamp = timestamp
                        .checked_add(duration)
                        .ok_or("recording timestamp overflow")?;
                    position = end;
                }
                offset = Some(position);
            }
        }
        if packets.is_empty() {
            return Err("recording fragment contains no Opus audio".into());
        }
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp4_atom::{Encode, Mfhd, Tfhd, Traf, Trun, TrunEntry};
    use woom_audio::{mux_packets, validate_ogg, OpusBuffer};

    const INIT: &[u8] = include_bytes!("../tests/fixtures/audio/init.mp4");
    const FIRST: &[u8] = include_bytes!("../tests/fixtures/audio/segment-1.m4s");
    const SECOND: &[u8] = include_bytes!("../tests/fixtures/audio/segment-2.m4s");

    #[test]
    fn remuxes_real_fragmented_opus_without_changing_packets() {
        let audio = RecordingAudio::new(INIT).unwrap();
        let first = audio.packets(FIRST).unwrap();
        let second = audio.packets(SECOND).unwrap();
        let packets = first.iter().chain(&second).copied().collect::<Vec<_>>();
        let bytes = mux_packets(&audio.head, packets.iter().copied()).unwrap();
        assert!(validate_ogg(&bytes, 1).unwrap() > 28_000);
        let mut reader = ogg::reading::PacketReader::new(Cursor::new(bytes));
        let head = reader.read_packet().unwrap().unwrap();
        assert_eq!(head.data[9], 1); // receivers downmix the stereo test source
        reader.read_packet().unwrap();
        for expected in packets {
            assert_eq!(reader.read_packet().unwrap().unwrap().data, expected);
        }
        assert!(reader.read_packet().unwrap().is_none());
    }

    #[test]
    fn handles_live777_init_and_rejects_truncated_or_out_of_bounds_media() {
        let audio = RecordingAudio::new(include_bytes!("../tests/fixtures/audio/live777-init.mp4"))
            .unwrap();
        let packet = [0xf8, 0xff, 0xfe]; // a 20 ms RFC 6716 silence packet
        let mut moof = Moof {
            mfhd: Mfhd { sequence_number: 1 },
            traf: vec![Traf {
                tfhd: Tfhd {
                    track_id: audio.track_id,
                    default_base_is_moof: true,
                    ..Default::default()
                },
                tfdt: Some(mp4_atom::Tfdt {
                    base_media_decode_time: 480_000,
                }),
                trun: vec![Trun {
                    data_offset: Some(0),
                    samples: vec![TrunEntry {
                        duration: Some(960),
                        size: Some(packet.len() as u32),
                        ..Default::default()
                    }]
                    .into(),
                }],
                ..Default::default()
            }],
        };
        let mut encoded = Vec::new();
        moof.encode(&mut encoded).unwrap();
        moof.traf[0].trun[0].data_offset = Some(encoded.len() as i32 + 8);
        encoded.clear();
        moof.encode(&mut encoded).unwrap();
        encoded.extend_from_slice(&11u32.to_be_bytes());
        encoded.extend_from_slice(b"mdat");
        encoded.extend_from_slice(&packet);
        assert_eq!(audio.packets(&encoded).unwrap(), vec![packet.as_slice()]);
        assert_eq!(audio.timed_packets(&encoded).unwrap()[0].0, 480_000);
        assert!(audio.packets(&encoded[..encoded.len() - 1]).is_err());
        moof.traf[0].trun[0].data_offset = Some(0);
        let mut invalid = Vec::new();
        moof.encode(&mut invalid).unwrap();
        invalid.extend_from_slice(&encoded[encoded.len() - 11..]);
        assert!(audio.packets(&invalid).is_err());
        moof.traf[0].tfdt = None;
        let mut missing_timestamp = Vec::new();
        moof.encode(&mut missing_timestamp).unwrap();
        assert!(audio
            .timed_packets(&missing_timestamp)
            .unwrap_err()
            .contains("timestamp"));
        assert!(RecordingAudio::new(&INIT[..INIT.len() - 1]).is_err());
    }

    #[test]
    fn independent_chunks_use_preroll_without_duplicating_audio_duration() {
        let mut buffer = OpusBuffer::new(Default::default(), 30);
        for _ in 0..50 {
            buffer.push(&[0xf8, 0xff, 0xfe]).unwrap();
        }
        assert_eq!(validate_ogg(&buffer.take().unwrap(), 1).unwrap(), 48_000);
        assert_eq!(buffer.samples(), 0);
        for _ in 0..10 {
            buffer.push(&[0xf8, 0xff, 0xfe]).unwrap();
        }
        assert_eq!(validate_ogg(&buffer.take().unwrap(), 1).unwrap(), 9600);
    }
}
