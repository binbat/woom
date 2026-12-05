//! Per-speaker caption pipeline: WHEP audio in -> local VAD -> Ogg/Opus framing ->
//! STT websocket -> caption posts back to WOOM.
//!
//! Partial transcripts of one utterance share a segment id and are throttled
//! to at most one post per `CAPTION_MIN_INTERVAL_MS` (latest wins); a final
//! transcript commits the segment immediately and a fresh id is generated for
//! the next utterance. STT disconnects are retried with exponential backoff
//! while the WHEP side keeps running; a WHEP failure terminates the pipeline
//! so the supervisor can respawn it.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::time::{sleep, Sleep};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, info_span, warn, Instrument};
use uuid::Uuid;

use crate::audio::{OpusBuffer, OpusHead, SAMPLE_RATE};
use crate::speech::{self, InputEvent};
use crate::stt::{ServerMessage, SttConnector};
use crate::whep::WhepSubscriber;
use crate::woom::{CaptionCorrector, CaptionSegment, WoomClient};
use crate::{Config, SpeakerKey};

const WHEP_CONNECT_INITIAL: Duration = Duration::from_secs(1);
const WHEP_CONNECT_MAX: Duration = Duration::from_secs(15);

type SleepOpt = Option<Pin<Box<Sleep>>>;

#[allow(clippy::too_many_arguments)]
pub async fn run(
    cfg: Arc<Config>,
    key: SpeakerKey,
    speaker_name: String,
    woom: WoomClient,
    stt: Arc<dyn SttConnector>,
    corrector: Option<Arc<CaptionCorrector>>,
    cancel: CancellationToken,
) {
    let span = info_span!(
        "speaker",
        room_id = %key.room_id,
        user_id = %key.user_id,
        name = %speaker_name,
    );
    run_inner(cfg, key, woom, stt, corrector, cancel)
        .instrument(span)
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    cfg: Arc<Config>,
    key: SpeakerKey,
    woom: WoomClient,
    stt: Arc<dyn SttConnector>,
    corrector: Option<Arc<CaptionCorrector>>,
    cancel: CancellationToken,
) {
    let Some(mut subscriber) = connect_whep_loop(&cfg, &key.user_id, &cancel).await else {
        return;
    };
    info!("caption pipeline started");

    let mut throttle = PartialThrottle::new(cfg.caption_min_interval);
    let mut segment_id = new_segment_id();
    let mut utterance_audio = OpusBuffer::new(OpusHead::default(), 30);
    let mut corrected_audio_len = 0u64;
    let mut recent_context = VecDeque::new();
    let correction_generation = Arc::new(AtomicU64::new(0));
    let mut correction_tick =
        tokio::time::interval(cfg.correction_interval.max(Duration::from_millis(1)));
    correction_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The interval's first tick is immediate; wait a full second before the
    // first provisional Paraformer pass.
    correction_tick.tick().await;

    let (_, empty_rx) = tokio::sync::mpsc::channel(1);
    let audio = std::mem::replace(&mut subscriber.audio_rx, empty_rx);
    let (mut input, input_task) =
        match speech::spawn(audio, stt, cfg.vad, cancel, subscriber.cancel_token()) {
            Ok(input) => input,
            Err(error) => {
                warn!("could not initialize speech detection: {error:#}");
                subscriber.shutdown().await;
                return;
            }
        };
    let mut flush_at: SleepOpt = None;

    loop {
        tokio::select! {
            event = input.recv() => {
                match event {
                    None => break,
                    Some(InputEvent::Reset) => {
                        correction_generation.fetch_add(1, Ordering::AcqRel);
                        throttle.on_final();
                        flush_at = None;
                        segment_id = new_segment_id();
                        utterance_audio.clear();
                        corrected_audio_len = 0;
                    }
                    Some(InputEvent::Audio(payload)) => {
                        if corrector.is_some() {
                            if let Err(error) = utterance_audio.push(&payload) {
                                warn!("buffering correction audio failed: {error}");
                            }
                        }
                    }
                    Some(InputEvent::Transcript(message)) => match message {
                        ServerMessage::Ready | ServerMessage::Done => debug!("STT session ready"),
                        ServerMessage::Partial { text } => {
                            if !text.trim().is_empty() {
                                match throttle.on_partial(text, Instant::now()) {
                                    Some(text) => {
                                        flush_at = None;
                                        post_caption(&woom, &key, &segment_id, &text, false).await;
                                    }
                                    None => {
                                        if flush_at.is_none() {
                                            if let Some(delay) = throttle.flush_after(Instant::now()) {
                                                flush_at = Some(Box::pin(sleep(delay)));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        ServerMessage::Final { text } => {
                            // Invalidate any in-flight provisional pass so it
                            // cannot overwrite the committed utterance.
                            correction_generation.fetch_add(1, Ordering::AcqRel);
                            throttle.on_final();
                            flush_at = None;
                            let text = text.trim().to_string();
                            if text.is_empty() {
                                debug!("ignoring empty final transcript");
                            } else {
                                post_caption(&woom, &key, &segment_id, &text, true).await;
                            }

                            let audio = utterance_audio.take().unwrap_or_else(|error| {
                                warn!("framing correction audio failed: {error}");
                                Vec::new()
                            });
                            corrected_audio_len = 0;
                            if let Some(corrector) = corrector.clone() {
                                let context = recent_context
                                    .iter()
                                    .cloned()
                                    .collect::<Vec<String>>()
                                    .join("\n")
                                    .chars()
                                    .rev()
                                    .take(1000)
                                    .collect::<Vec<char>>()
                                    .into_iter()
                                    .rev()
                                    .collect::<String>();
                                let correction_id = segment_id.clone();
                                let correction_key = key.clone();
                                let correction_woom = woom.clone();
                                let zipformer_text = text.clone();
                                if !audio.is_empty() {
                                    tokio::spawn(async move {
                                        match corrector.transcribe(audio, &context).await {
                                            Ok(corrected)
                                                if !corrected.is_empty()
                                                    && corrected != zipformer_text =>
                                            {
                                                info!("second-pass model revised a finalized caption");
                                                post_caption(
                                                    &correction_woom,
                                                    &correction_key,
                                                    &correction_id,
                                                    &corrected,
                                                    true,
                                                )
                                                .await;
                                            }
                                            Ok(_) => {}
                                            Err(error) => {
                                                warn!("caption correction failed: {error:#}");
                                            }
                                        }
                                    });
                                }
                                if !text.is_empty() {
                                    recent_context.push_back(text.clone());
                                    if recent_context.len() > 2 {
                                        recent_context.pop_front();
                                    }
                                }
                            }
                            segment_id = new_segment_id();
                        }
                        ServerMessage::Error { message } => {
                            warn!("STT server error: {message}");
                        }
                        ServerMessage::Unknown => debug!("ignoring unknown STT server message"),
                    },
                }
            }
            _ = poll_sleep(&mut flush_at), if flush_at.is_some() => {
                flush_at = None;
                if let Some(text) = throttle.flush(Instant::now()) {
                    post_caption(&woom, &key, &segment_id, &text, false).await;
                }
            }
            _ = correction_tick.tick(), if corrector.is_some() && !cfg.correction_interval.is_zero() => {
                // Paraformer is offline: each pass revises the complete audio
                // prefix accumulated for the current Zipformer utterance.
                // Only launch when at least one new second of audio arrived.
                if utterance_audio.samples() >= corrected_audio_len.saturating_add(u64::from(SAMPLE_RATE)) {
                    corrected_audio_len = utterance_audio.samples();
                    let audio = match utterance_audio.snapshot() {
                        Ok(audio) => audio,
                        Err(error) => { warn!("framing correction audio failed: {error}"); continue; }
                    };
                    let context = recent_context.iter().cloned().collect::<Vec<String>>().join("\n");
                    let correction_id = segment_id.clone();
                    let correction_key = key.clone();
                    let correction_woom = woom.clone();
                    let corrector = corrector.as_ref().expect("enabled by select guard").clone();
                    let generation = correction_generation.fetch_add(1, Ordering::AcqRel) + 1;
                    let latest_generation = correction_generation.clone();
                    tokio::spawn(async move {
                        match corrector.transcribe(audio, &context).await {
                            Ok(corrected) if !corrected.is_empty()
                                && latest_generation.load(Ordering::Acquire) == generation =>
                            {
                                info!("Paraformer revised the live caption");
                                post_caption(&correction_woom, &correction_key, &correction_id, &corrected, false).await;
                            }
                            Ok(_) => {}
                            Err(error) => warn!("live caption correction failed: {error:#}"),
                        }
                    });
                }
            }
        }
    }

    let _ = input_task.await;
    subscriber.shutdown().await;
    info!("caption pipeline stopped");
}

async fn poll_sleep(sleep_opt: &mut SleepOpt) {
    match sleep_opt.as_mut() {
        Some(sleep) => sleep.await,
        None => std::future::pending().await,
    }
}

/// WHEP subscribe with exponential backoff until success or cancellation.
async fn connect_whep_loop(
    cfg: &Config,
    stream_id: &str,
    cancel: &CancellationToken,
) -> Option<WhepSubscriber> {
    let mut backoff = Backoff::new(WHEP_CONNECT_INITIAL, WHEP_CONNECT_MAX);
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        match WhepSubscriber::connect(&cfg.live777_url, stream_id, cfg.live777_token.as_deref())
            .await
        {
            Ok(subscriber) => {
                info!(stream_id, "WHEP subscribed");
                return Some(subscriber);
            }
            Err(error) => {
                let delay = backoff.next_delay();
                warn!("WHEP subscribe failed, retrying in {delay:?}: {error:#}");
                tokio::select! {
                    _ = cancel.cancelled() => return None,
                    _ = sleep(delay) => {}
                }
            }
        }
    }
}

async fn post_caption(
    woom: &WoomClient,
    key: &SpeakerKey,
    segment_id: &str,
    text: &str,
    is_final: bool,
) {
    let segment = CaptionSegment {
        id: segment_id.to_string(),
        user_id: key.user_id.clone(),
        text: text.to_string(),
        translations: std::collections::HashMap::new(),
        is_final,
    };
    if let Err(error) = woom.post_caption(&key.room_id, &segment).await {
        warn!(is_final, "posting caption failed (dropped): {error:#}");
    }
}

fn new_segment_id() -> String {
    Uuid::new_v4().to_string()
}

/// Rate-limits partial transcripts: at most one post per `min_interval`,
/// and when several partials arrive inside the window only the latest is
/// kept for the throttled flush. Finals bypass the throttle entirely
/// (`on_final` also resets it, so the next utterance starts unthrottled).
pub struct PartialThrottle {
    min_interval: Duration,
    last_sent: Option<Instant>,
    pending: Option<String>,
}

impl PartialThrottle {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_sent: None,
            pending: None,
        }
    }

    /// A partial transcript arrived. `Some(text)` means post it immediately;
    /// `None` means it was throttled and stored as pending (latest wins).
    pub fn on_partial(&mut self, text: String, now: Instant) -> Option<String> {
        match self.last_sent {
            Some(last) if now.duration_since(last) < self.min_interval => {
                self.pending = Some(text);
                None
            }
            _ => {
                self.last_sent = Some(now);
                self.pending = None;
                Some(text)
            }
        }
    }

    /// Delay after which the pending partial may be flushed, if any.
    pub fn flush_after(&self, now: Instant) -> Option<Duration> {
        self.pending.as_ref()?;
        let elapsed = self
            .last_sent
            .map(|last| now.duration_since(last))
            .unwrap_or(self.min_interval);
        Some(self.min_interval.saturating_sub(elapsed))
    }

    /// Take the pending partial once the flush timer fired.
    pub fn flush(&mut self, now: Instant) -> Option<String> {
        let text = self.pending.take()?;
        self.last_sent = Some(now);
        Some(text)
    }

    /// A final transcript commits the segment: drop any pending partial and
    /// reset the rate limiter for the next utterance.
    pub fn on_final(&mut self) {
        self.pending = None;
        self.last_sent = None;
    }
}

/// Exponential backoff with a cap; `reset` after a success.
pub struct Backoff {
    initial: Duration,
    current: Duration,
    max: Duration,
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            current: initial,
            max,
        }
    }

    pub fn next_delay(&mut self) -> Duration {
        let delay = self.current;
        self.current = (self.current * 2).min(self.max);
        delay
    }

    pub fn reset(&mut self) {
        self.current = self.initial;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_millis(300);

    #[test]
    fn first_partial_posts_immediately() {
        let mut throttle = PartialThrottle::new(MIN);
        let now = Instant::now();
        assert_eq!(throttle.on_partial("a".into(), now), Some("a".to_string()));
    }

    #[test]
    fn partial_within_window_is_throttled_and_pending() {
        let mut throttle = PartialThrottle::new(MIN);
        let t0 = Instant::now();
        assert!(throttle.on_partial("a".into(), t0).is_some());
        assert_eq!(
            throttle.on_partial("ab".into(), t0 + Duration::from_millis(100)),
            None
        );
        let remaining = throttle
            .flush_after(t0 + Duration::from_millis(100))
            .unwrap();
        assert_eq!(remaining, Duration::from_millis(200));
        assert_eq!(
            throttle.flush(t0 + Duration::from_millis(300)),
            Some("ab".to_string())
        );
        assert_eq!(throttle.flush(t0 + Duration::from_millis(400)), None);
    }

    #[test]
    fn latest_partial_wins_within_window() {
        let mut throttle = PartialThrottle::new(MIN);
        let t0 = Instant::now();
        throttle.on_partial("a".into(), t0);
        throttle.on_partial("ab".into(), t0 + Duration::from_millis(50));
        throttle.on_partial("abc".into(), t0 + Duration::from_millis(150));
        assert_eq!(
            throttle.flush(t0 + Duration::from_millis(300)),
            Some("abc".to_string())
        );
    }

    #[test]
    fn partial_after_window_posts_immediately_and_discards_pending() {
        let mut throttle = PartialThrottle::new(MIN);
        let t0 = Instant::now();
        throttle.on_partial("a".into(), t0);
        throttle.on_partial("ab".into(), t0 + Duration::from_millis(50));
        assert_eq!(
            throttle.on_partial("abc".into(), t0 + Duration::from_millis(400)),
            Some("abc".to_string())
        );
        assert_eq!(throttle.flush_after(t0 + Duration::from_millis(400)), None);
    }

    #[test]
    fn flush_without_pending_is_none() {
        let mut throttle = PartialThrottle::new(MIN);
        assert_eq!(throttle.flush(Instant::now()), None);
        assert_eq!(throttle.flush_after(Instant::now()), None);
    }

    #[test]
    fn final_clears_pending_and_resets_window() {
        let mut throttle = PartialThrottle::new(MIN);
        let t0 = Instant::now();
        throttle.on_partial("a".into(), t0);
        throttle.on_partial("ab".into(), t0 + Duration::from_millis(50));
        throttle.on_final();
        assert_eq!(throttle.flush(t0 + Duration::from_millis(400)), None);
        // The next utterance's first partial posts immediately.
        assert_eq!(
            throttle.on_partial("next".into(), t0 + Duration::from_millis(100)),
            Some("next".to_string())
        );
    }

    #[test]
    fn zero_interval_never_throttles() {
        let mut throttle = PartialThrottle::new(Duration::ZERO);
        let now = Instant::now();
        assert!(throttle.on_partial("a".into(), now).is_some());
        assert!(throttle.on_partial("b".into(), now).is_some());
    }

    #[test]
    fn backoff_doubles_until_cap_and_resets() {
        let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(4));
        assert_eq!(backoff.next_delay(), Duration::from_secs(1));
        assert_eq!(backoff.next_delay(), Duration::from_secs(2));
        assert_eq!(backoff.next_delay(), Duration::from_secs(4));
        assert_eq!(backoff.next_delay(), Duration::from_secs(4));
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_secs(1));
    }
}
