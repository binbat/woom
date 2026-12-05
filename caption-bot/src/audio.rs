//! Preserve the original RTP Opus packets. Ogg framing is shared with WOOM;
//! model adapters decode for recognition. The separate VAD side path decodes
//! a local copy only to decide which packets to submit.

pub use woom_audio::{OpusBuffer, OpusHead, SAMPLE_RATE};
