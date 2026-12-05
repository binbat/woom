//! Detect voice on a decoded side copy; retain the original Opus for ASR.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{ensure, Context, Result};

#[derive(Clone, Copy)]
pub struct VadConfig {
    pub enabled: bool,
    pub pre_roll: Duration,
    pub silence: Duration,
    pub min_speech: Duration,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            pre_roll: Duration::from_millis(300),
            silence: Duration::from_millis(800),
            min_speech: Duration::from_millis(64),
        }
    }
}

impl VadConfig {
    pub fn from_env() -> Result<Self> {
        let enabled = match std::env::var("CAPTION_VAD_ENABLED").as_deref() {
            Err(_) | Ok("1" | "true" | "") => true,
            Ok("0" | "false") => false,
            _ => anyhow::bail!("CAPTION_VAD_ENABLED must be true, false, 1 or 0"),
        };
        let pre_roll = super::parse_env_u64("CAPTION_VAD_PRE_ROLL_MS", 300)?;
        let silence = super::parse_env_u64("CAPTION_VAD_SILENCE_MS", 800)?;
        let min_speech = super::parse_env_u64("CAPTION_VAD_MIN_SPEECH_MS", 64)?;
        ensure!(
            (80..=1000).contains(&pre_roll),
            "CAPTION_VAD_PRE_ROLL_MS must be 80..=1000"
        );
        ensure!(
            (200..=5000).contains(&silence),
            "CAPTION_VAD_SILENCE_MS must be 200..=5000"
        );
        ensure!(
            (16..=300).contains(&min_speech),
            "CAPTION_VAD_MIN_SPEECH_MS must be 16..=300"
        );
        Ok(Self {
            enabled,
            pre_roll: Duration::from_millis(pre_roll),
            silence: Duration::from_millis(silence),
            min_speech: Duration::from_millis(min_speech),
        })
    }
}

pub struct VoiceDetector {
    decoder: opus::Decoder,
    detector: earshot::Detector,
    pcm: Vec<i16>,
    scratch: Vec<i16>,
    last_voice: bool,
}

impl VoiceDetector {
    pub fn new() -> Result<Self> {
        Ok(Self {
            decoder: opus::Decoder::new(16_000, opus::Channels::Mono)
                .context("create VAD Opus decoder")?,
            detector: earshot::Detector::default(),
            pcm: Vec::with_capacity(2048),
            // Maximum Opus packet duration is 120 ms.
            scratch: vec![0; 1920],
            last_voice: false,
        })
    }

    pub fn is_voice(&mut self, packet: &[u8]) -> Result<bool> {
        let count = self.decoder.decode(packet, &mut self.scratch, false)?;
        self.pcm.extend_from_slice(&self.scratch[..count]);
        let mut voice = false;
        let complete = self.pcm.len() / earshot::FRAME_SIZE * earshot::FRAME_SIZE;
        if complete == 0 {
            return Ok(self.last_voice);
        }
        let (frames, _) = self.pcm.as_chunks::<{ earshot::FRAME_SIZE }>();
        for frame in frames {
            voice |= self.detector.predict(frame.as_slice()).is_voice();
        }
        self.pcm.drain(..complete);
        self.last_voice = voice;
        Ok(voice)
    }
}

#[derive(Debug)]
pub enum GateEvent {
    Audio(Vec<u8>),
    End,
}

pub struct SpeechGate {
    cfg: VadConfig,
    pre_roll: VecDeque<(Vec<u8>, u32)>,
    buffered_samples: u64,
    voice_samples: u64,
    silence_samples: u64,
    active: bool,
}

fn samples(duration: Duration) -> u64 {
    (duration.as_millis() as u64) * 48
}

impl SpeechGate {
    pub fn new(cfg: VadConfig) -> Self {
        Self {
            cfg,
            pre_roll: VecDeque::new(),
            buffered_samples: 0,
            voice_samples: 0,
            silence_samples: 0,
            active: false,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn push(&mut self, packet: Vec<u8>, voice: bool) -> Result<Vec<GateEvent>> {
        let count = u64::from(woom_audio::packet_samples(&packet)?);
        if !self.cfg.enabled {
            self.active = true;
            return Ok(vec![GateEvent::Audio(packet)]);
        }
        if self.active {
            self.silence_samples = if voice {
                0
            } else {
                self.silence_samples + count
            };
            let mut events = vec![GateEvent::Audio(packet)];
            if self.silence_samples >= samples(self.cfg.silence) {
                events.extend(self.finish());
            }
            return Ok(events);
        }
        self.voice_samples = if voice { self.voice_samples + count } else { 0 };
        self.pre_roll.push_back((packet, count as u32));
        self.buffered_samples += count;
        let limit = samples(self.cfg.pre_roll + self.cfg.min_speech);
        while self.buffered_samples > limit {
            let (_, count) = self.pre_roll.pop_front().expect("nonempty buffer");
            self.buffered_samples -= u64::from(count);
        }
        if self.voice_samples < samples(self.cfg.min_speech) {
            return Ok(vec![]);
        }
        self.active = true;
        self.buffered_samples = 0;
        self.silence_samples = 0;
        Ok(self
            .pre_roll
            .drain(..)
            .map(|(p, _)| GateEvent::Audio(p))
            .collect())
    }

    /// Also called on an RTP gap (DTX), where no silence packets arrive.
    pub fn finish(&mut self) -> Vec<GateEvent> {
        let active = std::mem::take(&mut self.active);
        self.pre_roll.clear();
        self.buffered_samples = 0;
        self.voice_samples = 0;
        self.silence_samples = 0;
        if active {
            vec![GateEvent::End]
        } else {
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet() -> Vec<u8> {
        vec![0xf8, 0xff, 0xfe]
    } // Real 20 ms Opus silence.

    #[test]
    fn silence_never_opens_a_session_and_pre_roll_is_bounded() {
        let mut gate = SpeechGate::new(VadConfig::default());
        for _ in 0..10000 {
            assert!(gate.push(packet(), false).unwrap().is_empty());
        }
        assert!(gate.buffered_samples <= samples(Duration::from_millis(364)));
        assert!(!gate.is_active());
    }

    #[test]
    fn preserves_onset_and_tail_and_reopens_after_silence() {
        let mut gate = SpeechGate::new(VadConfig::default());
        for _ in 0..100 {
            gate.push(packet(), false).unwrap();
        }
        for _ in 0..3 {
            assert!(gate.push(packet(), true).unwrap().is_empty());
        }
        let start = gate.push(packet(), true).unwrap();
        assert_eq!(start.len(), 18); // 280 ms preceding silence + 80 ms voice.
        for _ in 0..39 {
            assert_eq!(gate.push(packet(), false).unwrap().len(), 1);
        }
        assert!(matches!(
            gate.push(packet(), false).unwrap().last(),
            Some(GateEvent::End)
        ));
        assert!(gate.push(packet(), false).unwrap().is_empty());
        for _ in 0..3 {
            gate.push(packet(), true).unwrap();
        }
        assert!(!gate.push(packet(), true).unwrap().is_empty());
    }

    #[test]
    fn short_noise_is_ignored_and_speech_resets_the_tail_timer() {
        let mut gate = SpeechGate::new(VadConfig::default());
        for _ in 0..3 {
            gate.push(packet(), true).unwrap();
        }
        assert!(gate.push(packet(), false).unwrap().is_empty());
        for _ in 0..4 {
            gate.push(packet(), true).unwrap();
        }
        for _ in 0..39 {
            gate.push(packet(), false).unwrap();
        }
        gate.push(packet(), true).unwrap();
        assert_eq!(gate.push(packet(), false).unwrap().len(), 1);
        assert!(gate.is_active());
        assert!(matches!(gate.finish().as_slice(), [GateEvent::End]));
        assert!(gate.finish().is_empty());
    }

    #[test]
    fn disabled_gate_passes_silence_through() {
        let mut gate = SpeechGate::new(VadConfig {
            enabled: false,
            ..Default::default()
        });
        for _ in 0..100 {
            assert_eq!(gate.push(packet(), false).unwrap().len(), 1);
        }
    }

    #[test]
    fn real_opus_decoder_and_detector_reject_digital_silence() {
        let mut detector = VoiceDetector::new().unwrap();
        for _ in 0..100 {
            assert!(!detector.is_voice(&packet()).unwrap());
        }
        assert!(detector.is_voice(&[0xff]).is_err());
    }
}
