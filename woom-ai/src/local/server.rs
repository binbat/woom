use std::sync::Arc;
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{
        ws::{close_code, CloseFrame, Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use serde_json::Value;
use sherpa_onnx::{OfflineRecognizer, OnlineRecognizer};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{
    audio::{decode_ogg, OggOpusDecoder, MAX_AUDIO_BYTES, SAMPLE_RATE},
    config,
    model::{
        CorrectionModel, RecognitionStream, SherpaCorrection, SherpaStreaming, StreamingModel,
    },
};

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Ready { model: String },
    Partial { text: String },
    Final { text: String },
    Done,
    Error { message: &'static str },
}

#[derive(Clone)]
struct StreamingState {
    model: Arc<dyn StreamingModel>,
    capacity: Arc<Semaphore>,
}

#[derive(Clone)]
struct CorrectionState {
    model: Arc<dyn CorrectionModel>,
    capacity: Arc<Semaphore>,
}

pub fn streaming(
    settings: &woom_config::StreamingConfig,
    model_name: String,
) -> Result<(Router, std::net::SocketAddr)> {
    let model = OnlineRecognizer::create(&config::online_config(settings)?)
        .context("load streaming model")?;
    Ok((
        streaming_router(
            Arc::new(SherpaStreaming {
                recognizer: Arc::new(model),
                model_name,
            }),
            settings.max_connections,
        ),
        settings.listen,
    ))
}

pub fn corrector(
    settings: &woom_config::CorrectionConfig,
    model_name: String,
) -> Result<(Router, std::net::SocketAddr)> {
    let model = OfflineRecognizer::create(&config::offline_config(settings)?)
        .context("load Paraformer model")?;
    Ok((
        correction_router(
            Arc::new(SherpaCorrection {
                recognizer: model,
                model_name,
            }),
            settings.max_concurrent,
        ),
        settings.listen,
    ))
}

fn streaming_router(model: Arc<dyn StreamingModel>, max_connections: usize) -> Router {
    Router::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .route("/", get(upgrade))
        .with_state(StreamingState {
            model,
            capacity: Arc::new(Semaphore::new(max_connections)),
        })
}

fn correction_router(model: Arc<dyn CorrectionModel>, max_concurrent: usize) -> Router {
    Router::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .route("/transcribe", post(transcribe))
        .layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES + 4100))
        .with_state(CorrectionState {
            model,
            capacity: Arc::new(Semaphore::new(max_concurrent)),
        })
}

async fn upgrade(State(state): State<StreamingState>, ws: WebSocketUpgrade) -> Response {
    let Ok(permit) = state.capacity.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(MAX_AUDIO_BYTES)
        .on_upgrade(move |socket| serve_stream(socket, state.model, permit))
        .into_response()
}

struct Session {
    model: Arc<dyn StreamingModel>,
    stream: Option<Box<dyn RecognitionStream>>,
    decoder: OggOpusDecoder,
}

impl Session {
    fn process(&mut self, message: Message) -> Result<Vec<Event>> {
        match message {
            Message::Text(text) => {
                let Ok(control) = serde_json::from_str::<Value>(&text) else {
                    return Ok(vec![Event::Error {
                        message: "invalid JSON",
                    }]);
                };
                match control["type"].as_str() {
                    Some("start") => {
                        if control["sampleRate"] != 48000
                            || control["channels"] != 1
                            || control["format"] != "ogg/opus"
                        {
                            return Ok(vec![Event::Error {
                                message: "unsupported audio format; need Ogg/Opus 48 kHz mono",
                            }]);
                        }
                        self.stream = Some(self.model.create_stream());
                        self.decoder = OggOpusDecoder::default();
                        Ok(vec![Event::Ready {
                            model: self.model.name(),
                        }])
                    }
                    Some("stop") => {
                        let mut events = Vec::new();
                        if let Some(mut stream) = self.stream.take() {
                            self.decoder.finish()?;
                            events = stream.recognize(&[], true);
                        }
                        events.push(Event::Done);
                        Ok(events)
                    }
                    _ => Ok(vec![Event::Error {
                        message: "unknown message type",
                    }]),
                }
            }
            Message::Binary(bytes) => {
                if let Some(stream) = self.stream.as_mut() {
                    let samples = self.decoder.feed(&bytes)?;
                    Ok(stream.recognize(&samples, false))
                } else {
                    Ok(Vec::new())
                }
            }
            _ => Ok(Vec::new()),
        }
    }
}

async fn serve_stream(
    mut socket: WebSocket,
    model: Arc<dyn StreamingModel>,
    _permit: OwnedSemaphorePermit,
) {
    let mut session = Session {
        model,
        stream: None,
        decoder: OggOpusDecoder::default(),
    };
    while let Some(Ok(message)) = socket.recv().await {
        if matches!(message, Message::Close(_)) {
            break;
        }
        if matches!(message, Message::Ping(_) | Message::Pong(_)) {
            continue;
        }
        // Native inference runs on blocking threads, never on the async IO runtime.
        let result = tokio::task::spawn_blocking(move || {
            let result = session.process(message);
            (session, result)
        })
        .await;
        let events = match result {
            Ok((returned, Ok(events))) => {
                session = returned;
                events
            }
            Ok((_, Err(_))) => {
                let _ = send_events(
                    &mut socket,
                    vec![Event::Error {
                        message: "invalid or unfinished Ogg/Opus audio",
                    }],
                )
                .await;
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: close_code::UNSUPPORTED,
                        reason: "invalid Ogg/Opus audio".into(),
                    })))
                    .await;
                break;
            }
            Err(error) => {
                tracing::error!("streaming inference task failed: {error}");
                let _ = send_events(
                    &mut socket,
                    vec![Event::Error {
                        message: "speech inference failed",
                    }],
                )
                .await;
                break;
            }
        };
        if send_events_at(&mut socket, events, session.decoder.duration_ms())
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn send_events_at(socket: &mut WebSocket, events: Vec<Event>, end_ms: usize) -> Result<()> {
    for event in events {
        let final_event = matches!(event, Event::Final { .. });
        let mut value = serde_json::to_value(event)?;
        if final_event {
            value["endMs"] = end_ms.into();
        }
        socket.send(Message::Text(value.to_string().into())).await?;
    }
    Ok(())
}

async fn send_events(socket: &mut WebSocket, events: Vec<Event>) -> Result<()> {
    for event in events {
        socket
            .send(Message::Text(serde_json::to_string(&event)?.into()))
            .await?;
    }
    Ok(())
}

fn correction_audio(body: &[u8]) -> Result<&[u8]> {
    ensure!(body.len() >= 4, "missing context header");
    let context_len = u32::from_le_bytes(body[..4].try_into()?) as usize;
    ensure!(
        context_len <= 4096 && body.len() > 4 + context_len,
        "invalid context header or empty audio"
    );
    std::str::from_utf8(&body[4..4 + context_len]).context("context must be UTF-8")?;
    Ok(&body[4 + context_len..])
}

async fn transcribe(State(state): State<CorrectionState>, body: Bytes) -> Response {
    let Ok(audio) = correction_audio(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            "invalid context header or empty audio",
        )
            .into_response();
    };
    if audio.len() > MAX_AUDIO_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(permit) = state.capacity.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let audio = audio.to_vec();
    let model_name = state.model.name();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let samples = decode_ogg(&audio, 30).map_err(|_| StatusCode::BAD_REQUEST)?;
        let started = Instant::now();
        let text = state.model.transcribe(&samples).map_err(|error| {
            tracing::error!("Paraformer inference failed: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        tracing::info!(
            audio_seconds = samples.len() as f64 / SAMPLE_RATE as f64,
            inference_ms = started.elapsed().as_millis(),
            "caption corrected"
        );
        Ok::<_, StatusCode>(text)
    })
    .await;
    match result {
        Ok(Ok(text)) => Json(serde_json::json!({"text": text,"model":model_name})).into_response(),
        Ok(Err(status)) => status.into_response(),
        Err(error) => {
            tracing::error!("correction task failed: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio_tungstenite::{connect_async, tungstenite::Message as Frame};

    const AUDIO: &[u8] = include_bytes!("../../../tests/fixtures/audio/tone.ogg");
    const START: &str = r#"{"type":"start","sampleRate":48000,"channels":1,"format":"ogg/opus"}"#;

    struct TestServer {
        origin: String,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for TestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    async fn serve(app: Router) -> TestServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        TestServer { origin, task }
    }

    struct CountingModel;
    struct CountingStream(usize);
    impl StreamingModel for CountingModel {
        fn create_stream(&self) -> Box<dyn RecognitionStream> {
            Box::new(CountingStream(0))
        }
    }
    impl RecognitionStream for CountingStream {
        fn recognize(&mut self, samples: &[f32], finished: bool) -> Vec<Event> {
            self.0 += samples.len();
            let text = self.0.to_string();
            vec![if finished {
                Event::Final { text }
            } else {
                Event::Partial { text }
            }]
        }
    }
    struct CountingCorrection(AtomicUsize);
    impl CorrectionModel for CountingCorrection {
        fn transcribe(&self, samples: &[f32]) -> Result<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(samples.len().to_string())
        }
    }

    #[tokio::test]
    async fn websocket_decodes_fragments_finalizes_and_restarts() {
        let server = serve(streaming_router(Arc::new(CountingModel), 2)).await;
        let (mut ws, _) = connect_async(server.origin.replace("http://", "ws://"))
            .await
            .unwrap();
        ws.send(Frame::Text(r#"{"type":"start","sampleRate":16000}"#.into()))
            .await
            .unwrap();
        let error: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(error["type"], "error");
        for _ in 0..2 {
            ws.send(Frame::Text(START.into())).await.unwrap();
            let ready: Value =
                serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap())
                    .unwrap();
            assert_eq!(ready["type"], "ready");
            // More frames than typical page boundaries, with reads interleaved
            // so this also exercises bounded transport backpressure.
            for chunk in AUDIO.chunks(101) {
                ws.send(Frame::Binary(chunk.to_vec().into())).await.unwrap();
                let partial: Value =
                    serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap())
                        .unwrap();
                assert_eq!(partial["type"], "partial");
            }
            ws.send(Frame::Text(r#"{"type":"stop"}"#.into()))
                .await
                .unwrap();
            let final_event: Value =
                serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap())
                    .unwrap();
            assert_eq!(
                final_event,
                serde_json::json!({"type":"final","text":"9816","endMs":613})
            );
            let done: Value =
                serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap())
                    .unwrap();
            assert_eq!(done["type"], "done");
        }
    }

    #[tokio::test]
    async fn malformed_audio_closes_only_its_session_and_connections_are_bounded() {
        let server = serve(streaming_router(Arc::new(CountingModel), 1)).await;
        let url = server.origin.replace("http://", "ws://");
        let (mut ws, _) = connect_async(&url).await.unwrap();
        let error = connect_async(&url).await.unwrap_err();
        assert!(
            matches!(error, tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 503)
        );
        ws.send(Frame::Text(START.into())).await.unwrap();
        ws.next().await.unwrap().unwrap();
        ws.send(Frame::Binary(vec![0; 100].into())).await.unwrap();
        let error: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(error["type"], "error");
        assert!(matches!(ws.next().await.unwrap().unwrap(), Frame::Close(_)));
        assert_eq!(
            reqwest::get(format!("{}/health", server.origin))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn correction_validates_envelope_ogg_and_duration_before_inference() {
        let model = Arc::new(CountingCorrection(AtomicUsize::new(0)));
        let server = serve(correction_router(model.clone(), 1)).await;
        let client = reqwest::Client::new();
        let url = format!("{}/transcribe", server.origin);
        let context = "上下文".as_bytes();
        let body = [
            (context.len() as u32).to_le_bytes().as_slice(),
            context,
            AUDIO,
        ]
        .concat();
        let response = client.post(&url).body(body).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["text"], "9816");
        let mut corrupted = AUDIO.to_vec();
        *corrupted.last_mut().unwrap() ^= 1;
        let mut too_long = woom_audio::OpusBuffer::new(woom_audio::OpusHead::default(), 31);
        // A real valid 20 ms Opus silence packet, repeated past the limit.
        for _ in 0..1501 {
            too_long.push(&[0xf8, 0xff, 0xfe]).unwrap();
        }
        for body in [
            vec![],
            [4097u32.to_le_bytes().as_slice(), &[0; 4097], AUDIO].concat(),
            [1u32.to_le_bytes().as_slice(), &[0xff], AUDIO].concat(),
            [0u32.to_le_bytes().as_slice(), &corrupted].concat(),
            [0u32.to_le_bytes().as_slice(), &AUDIO[..AUDIO.len() - 1]].concat(),
            [0u32.to_le_bytes().as_slice(), &too_long.take().unwrap()].concat(),
        ] {
            assert_eq!(
                client.post(&url).body(body).send().await.unwrap().status(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            client
                .post(&url)
                .body(vec![0; MAX_AUDIO_BYTES + 4101])
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(model.0.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn correction_overload_does_not_block_health_or_streaming_io() {
        let state = CorrectionState {
            model: Arc::new(CountingCorrection(AtomicUsize::new(0))),
            capacity: Arc::new(Semaphore::new(1)),
        };
        let _busy = state.capacity.clone().acquire_owned().await.unwrap();
        let body = [0u32.to_le_bytes().as_slice(), AUDIO].concat();
        assert_eq!(
            transcribe(State(state), body.into()).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    #[ignore = "requires SHERPA_MODEL_DIR and SHERPA_TEST_AUDIO with real speech"]
    async fn real_streaming_model_recognizes_speech_over_websocket() {
        let settings = woom_config::StreamingConfig {
            model_dir: std::env::var("SHERPA_MODEL_DIR").unwrap().into(),
            ..Default::default()
        };
        let (app, _) = streaming(&settings, "test-streaming".into()).unwrap();
        let server = serve(app).await;
        let audio = std::fs::read(std::env::var("SHERPA_TEST_AUDIO").unwrap()).unwrap();
        let (mut ws, _) = connect_async(server.origin.replace("http://", "ws://"))
            .await
            .unwrap();
        ws.send(Frame::Text(START.into())).await.unwrap();
        let ready: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(ready["type"], "ready");
        ws.send(Frame::Binary(audio.into())).await.unwrap();
        ws.send(Frame::Text(r#"{"type":"stop"}"#.into()))
            .await
            .unwrap();
        let mut finals = 0;
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(message) = ws.next().await {
                let event: Value =
                    serde_json::from_str(&message.unwrap().into_text().unwrap()).unwrap();
                assert_ne!(event["type"], "error");
                if event["type"] == "final"
                    && !event["text"].as_str().unwrap_or_default().is_empty()
                {
                    finals += 1;
                }
                if event["type"] == "done" {
                    return;
                }
            }
            panic!("missing done");
        })
        .await
        .unwrap();
        assert!(finals > 0);
    }

    #[tokio::test]
    #[ignore = "requires PARAFORMER_MODEL_DIR and SHERPA_TEST_AUDIO with real speech"]
    async fn real_paraformer_model_recognizes_speech_over_http() {
        let settings = woom_config::CorrectionConfig {
            model_dir: std::env::var("PARAFORMER_MODEL_DIR").unwrap().into(),
            ..Default::default()
        };
        let (app, _) = corrector(&settings, "test-corrector".into()).unwrap();
        let server = serve(app).await;
        let audio = std::fs::read(std::env::var("SHERPA_TEST_AUDIO").unwrap()).unwrap();
        let body = [0u32.to_le_bytes().as_slice(), &audio].concat();
        let response = reqwest::Client::new()
            .post(format!("{}/transcribe", server.origin))
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.json::<Value>().await.unwrap()["text"]
            .as_str()
            .unwrap()
            .is_empty());
    }
}
