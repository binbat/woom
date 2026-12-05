//! Keep receiving RTP while cloud tasks connect or flush their final result.
//! Idle speakers own no ASR task. Each speech burst gets a fresh Ogg stream.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout, Sleep};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn, Instrument};

use crate::speaker::Backoff;
use crate::stt::{ServerMessage, SttConnector, SttReceiver, SttSender};
use crate::vad::{GateEvent, SpeechGate, VadConfig, VoiceDetector};

const MAX_PENDING_SAMPLES: u64 = 48_000 * 10;
// Allow the gateway to drain the provider and finish its bounded revision.
const FINAL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_DRAINING: usize = 16;
type Connection = (Box<dyn SttSender>, Box<dyn SttReceiver>);
type Connecting = Pin<Box<dyn Future<Output = Result<(Connection, i64)>> + Send>>;
type Timer = Option<Pin<Box<Sleep>>>;

pub enum InputEvent {
    /// Resets caption throttling when the recognizer starts a fresh task.
    Reset,
    Transcript(ServerMessage, i64),
}

struct Session {
    tx: Box<dyn SttSender>,
    rx: Box<dyn SttReceiver>,
    partial: String,
    partial_id: Option<String>,
    partial_start_ms: u64,
    started_at_ms: i64,
    pending_revisions: HashMap<String, (String, u64)>,
    finishing: bool,
    samples: u64,
}

impl Session {
    fn new((tx, rx): Connection, started_at_ms: i64) -> Self {
        Self {
            tx,
            rx,
            partial: String::new(),
            partial_id: None,
            partial_start_ms: 0,
            started_at_ms,
            pending_revisions: HashMap::new(),
            finishing: false,
            samples: 0,
        }
    }
}

pub fn spawn(
    audio: mpsc::Receiver<Vec<u8>>,
    connector: Arc<dyn SttConnector>,
    cfg: VadConfig,
    cancel: CancellationToken,
    whep_cancel: CancellationToken,
) -> Result<(mpsc::Receiver<InputEvent>, JoinHandle<()>)> {
    let mut detector = cfg.enabled.then(VoiceDetector::new).transpose()?;
    let (events, rx) = mpsc::channel(250);
    let task = tokio::spawn(
        run(
            audio,
            events,
            connector,
            cfg,
            cancel,
            whep_cancel,
            move |packet| detector.as_mut().map_or(Ok(true), |d| d.is_voice(packet)),
        )
        .instrument(tracing::Span::current()),
    );
    Ok((rx, task))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn connect(connector: Arc<dyn SttConnector>, started_at_ms: i64) -> Connecting {
    Box::pin(async move {
        timeout(Duration::from_secs(30), async move {
            let (mut tx, mut rx) = connector.connect().await?;
            tx.start().await?;
            match rx.next().await? {
                Some(ServerMessage::Ready) => Ok(((tx, rx), started_at_ms)),
                _ => anyhow::bail!("ASR did not acknowledge start"),
            }
        })
        .await
        .context("ASR connect timeout")?
    })
}

async fn timer(timer: &mut Timer) {
    match timer {
        Some(t) => t.await,
        None => std::future::pending().await,
    }
}

async fn connecting(future: &mut Option<Connecting>) -> Result<(Connection, i64)> {
    match future {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

async fn receive(session: &mut Option<Session>) -> Result<Option<ServerMessage>> {
    match session {
        Some(s) => s.rx.next().await,
        None => std::future::pending().await,
    }
}

async fn transcript(
    session: &mut Session,
    message: ServerMessage,
    events: &mpsc::Sender<InputEvent>,
) {
    match &message {
        ServerMessage::Partial {
            text,
            segment_id,
            start_ms,
        } => {
            session.partial.clone_from(text);
            session.partial_id.clone_from(segment_id);
            session.partial_start_ms = *start_ms;
        }
        ServerMessage::Final {
            text,
            segment_id,
            defer_translation,
            start_ms,
        } => {
            session.partial.clear();
            if *defer_translation {
                if let Some(id) = segment_id {
                    session
                        .pending_revisions
                        .insert(id.clone(), (text.clone(), *start_ms));
                }
            }
        }
        ServerMessage::Revised { segment_id, .. } => {
            session.pending_revisions.remove(segment_id);
        }
        _ => {}
    }
    let started_at_ms = session
        .started_at_ms
        .saturating_add(i64::try_from(message.start_ms()).unwrap_or(i64::MAX));
    let _ = events
        .send(InputEvent::Transcript(message, started_at_ms))
        .await;
}

async fn close_session(session: &mut Option<Session>, events: &mpsc::Sender<InputEvent>) {
    if let Some(mut session) = session.take() {
        // A failed provider may never finalize an already displayed partial.
        if !session.partial.is_empty() {
            let _ = events
                .send(InputEvent::Transcript(
                    ServerMessage::Final {
                        segment_id: session.partial_id.take(),
                        start_ms: session.partial_start_ms,
                        defer_translation: false,
                        text: std::mem::take(&mut session.partial),
                    },
                    session
                        .started_at_ms
                        .saturating_add(session.partial_start_ms as i64),
                ))
                .await;
        }
        // Release translation if the connection ended before its revision arrived.
        for (segment_id, (text, start_ms)) in session.pending_revisions.drain() {
            let _ = events
                .send(InputEvent::Transcript(
                    ServerMessage::Revised {
                        segment_id,
                        text,
                        start_ms,
                    },
                    session.started_at_ms.saturating_add(start_ms as i64),
                ))
                .await;
        }
        let _ = timeout(Duration::from_millis(200), session.tx.close()).await;
        debug!(
            audio_seconds = session.samples as f64 / 48_000.0,
            "ASR speech task closed"
        );
    }
}

// Own each stopped connection until its finals/revisions arrive, independently
// of the next live connection. IDs keep delayed results attached to their utterance.
async fn drain_session(mut session: Session, events: mpsc::Sender<InputEvent>) {
    let _ = timeout(FINAL_TIMEOUT, async {
        loop {
            match session.rx.next().await? {
                Some(ServerMessage::Done) | None => break,
                Some(message) => {
                    if let ServerMessage::Partial {
                        text,
                        segment_id,
                        start_ms,
                    } = message
                    {
                        session.partial = text;
                        session.partial_id = segment_id;
                        session.partial_start_ms = start_ms;
                    } else {
                        transcript(&mut session, message, &events).await;
                    }
                }
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    close_session(&mut Some(session), &events).await;
}

#[allow(clippy::too_many_arguments)]
async fn run(
    mut audio: mpsc::Receiver<Vec<u8>>,
    events: mpsc::Sender<InputEvent>,
    connector: Arc<dyn SttConnector>,
    cfg: VadConfig,
    cancel: CancellationToken,
    whep_cancel: CancellationToken,
    mut detect: impl FnMut(&[u8]) -> Result<bool> + Send,
) {
    let mut gate = SpeechGate::new(cfg);
    let mut pending = VecDeque::new();
    let mut pending_samples = 0u64;
    let mut session: Option<Session> = None;
    let mut connection: Option<Connecting> = None;
    let mut retry_at: Timer = None;
    let mut idle_at: Timer = None;
    let mut draining = JoinSet::new();
    let mut backoff = Backoff::new(Duration::from_millis(500), Duration::from_secs(10));
    let mut packet_errors = 0u64;

    loop {
        // An End left over after a failed connection needs no new task.
        while session.is_none() && matches!(pending.front(), Some((GateEvent::End, _))) {
            pending.pop_front();
        }
        if session.is_none() && connection.is_none() && retry_at.is_none() && !pending.is_empty() {
            retry_at = Some(Box::pin(sleep(Duration::ZERO)));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = whep_cancel.cancelled() => break,
            _ = events.closed() => break,
            message = receive(&mut session), if session.is_some() => {
                match message {
                    Ok(Some(ServerMessage::Done)) | Ok(None) | Err(_) => {
                        let interrupted = session.as_ref().is_some_and(|s| !s.finishing);
                        close_session(&mut session, &events).await;
                        if interrupted {
                            warn!("ASR stream interrupted; reconnecting");
                            retry_at = Some(Box::pin(sleep(backoff.next_delay())));
                        }
                    }
                    Ok(Some(ServerMessage::Error { .. })) => {
                        warn!("ASR task failed; retrying buffered audio");
                        close_session(&mut session, &events).await;
                        retry_at = Some(Box::pin(sleep(backoff.next_delay())));
                    }
                    Ok(Some(message)) => transcript(session.as_mut().unwrap(), message, &events).await,
                }
            }
            _ = draining.join_next(), if !draining.is_empty() => {},
            result = connecting(&mut connection), if connection.is_some() => {
                connection = None;
                match result {
                    Ok((pair, started_at_ms)) => {
                        session = Some(Session::new(pair, started_at_ms));
                        backoff.reset();
                        let _ = events.send(InputEvent::Reset).await;
                        debug!("ASR speech task opened");
                    }
                    Err(error) => {
                        warn!("ASR connection failed; retrying: {error:#}");
                        retry_at = Some(Box::pin(sleep(backoff.next_delay())));
                    }
                }
            }
            _ = timer(&mut retry_at), if retry_at.is_some() => {
                retry_at = None;
                if session.is_none() && !pending.is_empty() {
                    connection = Some(connect(connector.clone(), pending.front().unwrap().1));
                }
            }
            _ = timer(&mut idle_at), if idle_at.is_some() => {
                idle_at = None;
                pending.extend(gate.finish().into_iter().map(|event| (event, now_ms())));
            }
            packet = audio.recv() => {
                let Some(packet) = packet else { break };
                if woom_audio::packet_samples(&packet).is_err() {
                    continue;
                }
                // Fail open if a valid-duration packet cannot be decoded: a
                // detector failure must not silently discard somebody's voice.
                let voice = detect(&packet).unwrap_or_else(|_| {
                    packet_errors += 1;
                    if packet_errors <= 3 || packet_errors.is_multiple_of(100) {
                        warn!("VAD decode failed; forwarding packet ({packet_errors} failures)");
                    }
                    true
                });
                let accepted = gate.push(packet, voice).expect("validated Opus duration");
                // Timestamp the queued audio before a provider handshake or
                // final/revision can delay it, including VAD preroll.
                let mut remaining = accepted.iter().filter_map(|event| match event {
                    GateEvent::Audio(packet) => Some(u64::from(woom_audio::packet_samples(packet).unwrap())),
                    GateEvent::End => None,
                }).sum::<u64>();
                let captured_at_ms = now_ms();
                for event in accepted {
                    let started_at_ms = captured_at_ms.saturating_sub((remaining / 48) as i64);
                    if let GateEvent::Audio(ref packet) = event {
                        let count = u64::from(woom_audio::packet_samples(packet).unwrap());
                        pending_samples += count;
                        remaining -= count;
                    }
                    pending.push_back((event, started_at_ms));
                }
                // Opus DTX may send sparse silence packets. Those packets
                // must not extend the wall-clock deadline after the last voice.
                if !cfg.enabled || !gate.is_active() {
                    idle_at = None;
                } else if voice || idle_at.is_none() {
                    idle_at = Some(Box::pin(sleep(cfg.silence)));
                }
                if pending_samples > MAX_PENDING_SAMPLES {
                    warn!("ASR audio queue exceeded 10 seconds; dropping buffered audio");
                    pending.clear();
                    pending_samples = 0;
                    gate.finish();
                    if session.is_some() { pending.push_back((GateEvent::End, now_ms())); }
                    connection = None;
                    idle_at = None;
                }
            }
            _ = std::future::ready(()), if session.as_ref().is_some_and(|s| !s.finishing) && !pending.is_empty() => {
                let s = session.as_mut().unwrap();
                let (event, started_at_ms) = pending.pop_front().unwrap();
                let result = match event {
                    GateEvent::Audio(packet) => {
                        let count = u64::from(woom_audio::packet_samples(&packet).unwrap());
                        pending_samples -= count;
                        let result = timeout(Duration::from_secs(2), s.tx.send_opus(&packet)).await;
                        if matches!(result, Ok(Ok(()))) {
                            s.samples += count;
                        } else {
                            pending_samples += count;
                            pending.push_front((GateEvent::Audio(packet), started_at_ms));
                        }
                        result
                    }
                    GateEvent::End => {
                        s.finishing = true;
                        timeout(Duration::from_secs(2), s.tx.stop()).await
                    }
                };
                if !matches!(result, Ok(Ok(()))) {
                    warn!("ASR send failed; reconnecting");
                    close_session(&mut session, &events).await;
                    retry_at = Some(Box::pin(sleep(backoff.next_delay())));
                } else if session.as_ref().is_some_and(|s| s.finishing) {
                    let stopped = session.take().unwrap();
                    if draining.len() < MAX_DRAINING {
                        draining.spawn(drain_session(stopped, events.clone()));
                    } else {
                        warn!("too many pending ASR revisions; keeping original captions");
                        close_session(&mut Some(stopped), &events).await;
                    }
                }
            }
        }
    }

    // Keep the receiver alive until the provider flushes the final sentence.
    // The caption consumer continues draining these events during shutdown.
    let _ = timeout(FINAL_TIMEOUT, async {
        if session.is_none() {
            if let Some(future) = connection.take() {
                if let Ok((pair, started_at_ms)) = future.await {
                    session = Some(Session::new(pair, started_at_ms));
                    let _ = events.send(InputEvent::Reset).await;
                }
            }
        }
        if let Some(s) = session.as_mut() {
            if !s.finishing {
                while let Some((GateEvent::Audio(packet), _)) = pending.pop_front() {
                    s.tx.send_opus(&packet).await?;
                }
                s.tx.stop().await?;
            }
            loop {
                match s.rx.next().await? {
                    Some(ServerMessage::Done) | None => break,
                    Some(message) => transcript(s, message, &events).await,
                }
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    close_session(&mut session, &events).await;
    let _ = timeout(FINAL_TIMEOUT, async {
        while draining.join_next().await.is_some() {}
    })
    .await;
    draining.abort_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    #[derive(Default)]
    struct Mock {
        opens: AtomicUsize,
        stops: AtomicUsize,
        packets: Mutex<Vec<Vec<u8>>>,
        delay: Duration,
        finish_delay: Duration,
        failures: AtomicUsize,
        send_failures: AtomicUsize,
    }

    struct Sender {
        state: Arc<Mock>,
        messages: mpsc::UnboundedSender<ServerMessage>,
    }

    struct Receiver(mpsc::UnboundedReceiver<ServerMessage>);

    #[async_trait]
    impl SttConnector for Arc<Mock> {
        async fn connect(&self) -> Result<Connection> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            sleep(self.delay).await;
            if self
                .failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                anyhow::bail!("provider unavailable");
            }
            let (tx, rx) = mpsc::unbounded_channel();
            Ok((
                Box::new(Sender {
                    state: self.clone(),
                    messages: tx,
                }),
                Box::new(Receiver(rx)),
            ))
        }
    }

    #[async_trait]
    impl SttSender for Sender {
        async fn start(&mut self) -> Result<()> {
            self.messages.send(ServerMessage::Ready)?;
            Ok(())
        }
        async fn send_opus(&mut self, packet: &[u8]) -> Result<()> {
            if self
                .state
                .send_failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                anyhow::bail!("send failed");
            }
            self.state.packets.lock().unwrap().push(packet.to_vec());
            self.messages.send(ServerMessage::Partial {
                start_ms: 0,
                segment_id: None,
                text: "draft".to_string(),
            })?;
            Ok(())
        }
        async fn stop(&mut self) -> Result<()> {
            self.state.stops.fetch_add(1, Ordering::SeqCst);
            let messages = self.messages.clone();
            let delay = self.state.finish_delay.max(Duration::from_millis(20));
            tokio::spawn(async move {
                sleep(delay).await;
                let _ = messages.send(ServerMessage::Final {
                    start_ms: 0,
                    segment_id: None,
                    defer_translation: false,
                    text: "final sentence".to_string(),
                });
                let _ = messages.send(ServerMessage::Done);
            });
            Ok(())
        }
    }

    #[async_trait]
    impl SttReceiver for Receiver {
        async fn next(&mut self) -> Result<Option<ServerMessage>> {
            Ok(self.0.recv().await)
        }
    }

    #[tokio::test]
    async fn interrupted_revisions_release_only_unrevised_finals() {
        let mock = Arc::new(Mock::default());
        let mut session = Session::new(mock.connect().await.unwrap(), 1000);
        let (tx, mut rx) = mpsc::channel(16);
        for id in ["completed", "interrupted"] {
            transcript(
                &mut session,
                ServerMessage::Final {
                    start_ms: 0,
                    text: format!("original {id}"),
                    segment_id: Some(id.into()),
                    defer_translation: true,
                },
                &tx,
            )
            .await;
            rx.recv().await.unwrap();
        }
        transcript(
            &mut session,
            ServerMessage::Revised {
                start_ms: 0,
                text: "corrected".into(),
                segment_id: "completed".into(),
            },
            &tx,
        )
        .await;
        rx.recv().await.unwrap();
        close_session(&mut Some(session), &tx).await;
        assert!(matches!(rx.recv().await, Some(InputEvent::Transcript(
            ServerMessage::Revised { segment_id, text, .. }, _
        )) if segment_id == "interrupted" && text == "original interrupted"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn draining_finals_and_disconnect_fallbacks_keep_speech_time() {
        let mock = Arc::new(Mock::default());
        let (tx, mut rx) = mpsc::channel(16);
        let mut later = Session::new(mock.connect().await.unwrap(), 2000);
        let mut earlier = Session::new(mock.connect().await.unwrap(), 1000);
        transcript(
            &mut later,
            ServerMessage::Final {
                text: "later".into(),
                segment_id: Some("later".into()),
                start_ms: 100,
                defer_translation: false,
            },
            &tx,
        )
        .await;
        transcript(
            &mut earlier,
            ServerMessage::Partial {
                text: "earlier".into(),
                segment_id: Some("earlier".into()),
                start_ms: 200,
            },
            &tx,
        )
        .await;
        close_session(&mut Some(earlier), &tx).await;
        assert!(matches!(
            rx.recv().await,
            Some(InputEvent::Transcript(ServerMessage::Final { .. }, 2100))
        ));
        assert!(matches!(
            rx.recv().await,
            Some(InputEvent::Transcript(ServerMessage::Partial { .. }, 1200))
        ));
        assert!(matches!(
            rx.recv().await,
            Some(InputEvent::Transcript(ServerMessage::Final { .. }, 1200))
        ));
        transcript(
            &mut later,
            ServerMessage::Final {
                text: "unrevised".into(),
                segment_id: Some("unrevised".into()),
                start_ms: 400,
                defer_translation: true,
            },
            &tx,
        )
        .await;
        rx.recv().await.unwrap();
        close_session(&mut Some(later), &tx).await;
        assert!(matches!(
            rx.recv().await,
            Some(InputEvent::Transcript(ServerMessage::Revised { .. }, 2400))
        ));
    }

    async fn settle() {
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
    }

    fn worker(
        state: Arc<Mock>,
    ) -> (
        mpsc::Sender<Vec<u8>>,
        mpsc::Receiver<InputEvent>,
        CancellationToken,
        JoinHandle<()>,
    ) {
        let (audio_tx, audio_rx) = mpsc::channel(250);
        let (events_tx, events_rx) = mpsc::channel(2000);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(
            audio_rx,
            events_tx,
            Arc::new(state),
            VadConfig::default(),
            cancel.clone(),
            CancellationToken::new(),
            |p| Ok(p[1] == 1),
        ));
        (audio_tx, events_rx, cancel, task)
    }

    async fn send(audio: &mpsc::Sender<Vec<u8>>, count: usize, voice: bool) {
        for _ in 0..count {
            audio.send(vec![0xf8, u8::from(voice), 0xfe]).await.unwrap();
        }
        settle().await;
    }

    #[tokio::test(start_paused = true)]
    async fn idle_speakers_make_no_calls_and_connection_preserves_onset() {
        let state = Arc::new(Mock {
            delay: Duration::from_millis(200),
            ..Default::default()
        });
        let (audio, mut events, cancel, task) = worker(state.clone());
        send(&audio, 100, false).await;
        tokio::time::advance(Duration::from_secs(60)).await;
        settle().await;
        assert_eq!(state.opens.load(Ordering::SeqCst), 0);
        send(&audio, 4, true).await;
        send(&audio, 5, false).await; // Arrives during the cloud handshake.
        assert!(state.packets.lock().unwrap().is_empty());
        tokio::time::advance(Duration::from_millis(200)).await;
        settle().await;
        assert_eq!(state.packets.lock().unwrap().len(), 23); // 18 onset + 5 newer packets.
        send(&audio, 35, false).await;
        assert_eq!(state.stops.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_millis(20)).await;
        settle().await;
        let mut finals = 0;
        while let Ok(event) = events.try_recv() {
            if let InputEvent::Transcript(ServerMessage::Final { text, .. }, _) = event {
                assert_eq!(text, "final sentence");
                finals += 1;
            }
        }
        assert_eq!(finals, 1);
        send(&audio, 100, false).await;
        assert_eq!(state.opens.load(Ordering::SeqCst), 1);
        cancel.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn dtx_gap_flushes_final_and_new_speech_during_flush_is_retained() {
        let state = Arc::new(Mock::default());
        let (audio, mut events, cancel, task) = worker(state.clone());
        send(&audio, 4, true).await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        tokio::time::advance(Duration::from_millis(400)).await;
        send(&audio, 1, false).await; // Sparse Opus DTX packet must not extend the deadline.
        tokio::time::advance(Duration::from_millis(400)).await;
        settle().await;
        assert_eq!(state.stops.load(Ordering::SeqCst), 1);
        send(&audio, 4, true).await; // Next utterance while previous final is pending.
        tokio::time::advance(Duration::from_millis(20)).await;
        settle().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(state.opens.load(Ordering::SeqCst), 2);
        assert_eq!(state.packets.lock().unwrap().len(), 9);
        cancel.cancel();
        settle().await;
        tokio::time::advance(Duration::from_millis(20)).await;
        task.await.unwrap();
        let mut order = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                InputEvent::Reset => order.push("reset"),
                InputEvent::Transcript(ServerMessage::Final { .. }, _) => order.push("final"),
                _ => {}
            }
        }
        assert_eq!(order, ["reset", "reset", "final", "final"]);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_revision_does_not_delay_the_next_speech_connection() {
        let state = Arc::new(Mock {
            finish_delay: Duration::from_secs(8),
            ..Default::default()
        });
        let (audio, mut events, cancel, task) = worker(state.clone());
        send(&audio, 4, true).await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        send(&audio, 40, false).await;
        assert_eq!(state.stops.load(Ordering::SeqCst), 1);
        send(&audio, 20, true).await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(state.opens.load(Ordering::SeqCst), 2);
        assert_eq!(state.packets.lock().unwrap().len(), 64);
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(
                event,
                InputEvent::Transcript(ServerMessage::Final { .. }, _)
            ));
        }
        cancel.cancel();
        tokio::time::advance(Duration::from_secs(9)).await;
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn failed_start_retries_without_losing_buffered_speech() {
        let state = Arc::new(Mock {
            failures: AtomicUsize::new(1),
            ..Default::default()
        });
        let (audio, _events, cancel, task) = worker(state.clone());
        send(&audio, 4, true).await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        tokio::time::advance(Duration::from_millis(501)).await;
        settle().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(state.opens.load(Ordering::SeqCst), 2);
        assert_eq!(state.packets.lock().unwrap().len(), 4);
        cancel.cancel();
        settle().await;
        tokio::time::advance(Duration::from_millis(20)).await;
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn failed_send_retries_the_packet_and_an_outage_cannot_grow_the_queue_forever() {
        let state = Arc::new(Mock {
            send_failures: AtomicUsize::new(1),
            ..Default::default()
        });
        let (audio, _events, cancel, task) = worker(state.clone());
        send(&audio, 4, true).await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        tokio::time::advance(Duration::from_millis(501)).await;
        settle().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(state.packets.lock().unwrap().len(), 4);
        cancel.cancel();
        settle().await;
        tokio::time::advance(Duration::from_millis(20)).await;
        task.await.unwrap();

        let state = Arc::new(Mock {
            delay: Duration::from_secs(1),
            ..Default::default()
        });
        let (audio, _events, cancel, task) = worker(state.clone());
        send(&audio, 600, true).await; // 12 s exceeds the 10 s pending limit.
        tokio::time::advance(Duration::from_millis(1001)).await;
        settle().await;
        let count = state.packets.lock().unwrap().len();
        assert!(
            count > 0 && count < 500,
            "outage queue was not bounded: {count}"
        );
        cancel.cancel();
        settle().await;
        tokio::time::advance(Duration::from_millis(20)).await;
        task.await.unwrap();
    }
}
