//! Normalizes provider events and owns utterance audio and second-pass revisions.
use crate::{CaptionSttProvider, Engine};
use axum::extract::ws::{Message as ClientFrame, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::HashMap, io::Cursor};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::header, Message as ProviderFrame},
};
use woom_audio::{OpusHead, SAMPLE_RATE};

const USAGE_CHECKPOINT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

struct SubmittedAudio {
    reader: ogg::reading::PacketReader<Cursor<Vec<u8>>>,
    pending: Vec<u8>,
    samples: u64,
    skip: u64,
    invalid: bool,
}

impl SubmittedAudio {
    fn new() -> Self {
        Self {
            reader: ogg::reading::PacketReader::new(Cursor::new(Vec::new())),
            pending: Vec::new(),
            samples: 0,
            skip: 0,
            invalid: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.invalid {
            return;
        }
        self.pending.extend_from_slice(bytes);
        loop {
            if self.pending.len() < 4 {
                return;
            }
            if &self.pending[..4] != b"OggS" {
                self.invalid = true;
                return;
            }
            if self.pending.len() < 27 {
                return;
            }
            let segments = self.pending[26] as usize;
            let header_len = 27 + segments;
            if self.pending.len() < header_len {
                return;
            }
            let body_len: usize = self.pending[27..header_len]
                .iter()
                .map(|length| *length as usize)
                .sum();
            let page_len = header_len + body_len;
            if self.pending.len() < page_len {
                return;
            }
            let page: Vec<_> = self.pending.drain(..page_len).collect();
            self.reader.get_mut().get_mut().extend_from_slice(&page);
            self.read_packets();
            if self.invalid {
                return;
            }
        }
    }

    fn read_packets(&mut self) {
        loop {
            match self.reader.read_packet() {
                Ok(Some(packet)) => {
                    if packet.data.starts_with(b"OpusHead") {
                        self.skip = packet
                            .data
                            .get(10..12)
                            .and_then(|bytes| bytes.try_into().ok())
                            .map(u16::from_le_bytes)
                            .unwrap_or(0)
                            .into();
                    } else if !packet.data.starts_with(b"OpusTags") {
                        self.samples +=
                            woom_audio::packet_samples(&packet.data).unwrap_or(0) as u64;
                    }
                }
                Ok(None) => {
                    let position = self.reader.get_ref().position();
                    if position == self.reader.get_ref().get_ref().len() as u64 {
                        let cursor = self.reader.get_mut();
                        cursor.set_position(0);
                        cursor.get_mut().clear();
                    }
                    break;
                }
                Err(_) => {
                    self.invalid = true;
                    break;
                }
            }
        }
    }

    fn duration_ms(&self) -> u64 {
        self.samples.saturating_sub(self.skip) * 1000 / 48000
    }
}

fn update_live_usage(
    attempt: &mut woom_usage::Attempt,
    caption_started: &tokio::time::Instant,
    submitted_ms: u64,
) {
    let active_ms = u64::try_from(caption_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    attempt
        .record
        .measurements
        .insert("caption.active.ms".into(), active_ms);
    attempt
        .record
        .measurements
        .insert("audio.submitted.ms".into(), submitted_ms);
}

fn checkpoint_live_usage(
    attempt: &mut Option<woom_usage::Attempt>,
    caption_started: &tokio::time::Instant,
    submitted_ms: u64,
) {
    if let Some(attempt) = attempt {
        update_live_usage(attempt, caption_started, submitted_ms);
        // An active session cannot be "complete": provider usage events arrive
        // before the final checkpoint. Only `finish` may declare it complete.
        attempt.record.completeness = "pending".into();
        attempt.checkpoint_detached();
    }
}

struct Emitter {
    socket: WebSocket,
    engine: Engine,
    audio: Vec<u8>,
    cut: u64,
    segment_start_ms: u64,
    segment: String,
    context: String,
    keywords: String,
    jobs: tokio::task::JoinSet<(String, String)>,
    pending: HashMap<String, (String, u64)>,
    done: bool,
}
impl Emitter {
    fn new(socket: WebSocket, engine: Engine) -> Self {
        Self {
            socket,
            engine,
            audio: Vec::new(),
            cut: 0,
            segment_start_ms: 0,
            segment: uuid::Uuid::new_v4().to_string(),
            context: String::new(),
            keywords: String::new(),
            jobs: tokio::task::JoinSet::new(),
            pending: HashMap::new(),
            done: false,
        }
    }
    async fn send(&mut self, frame: ClientFrame) -> anyhow::Result<()> {
        let ClientFrame::Text(ref s) = frame else {
            self.socket.send(frame).await?;
            return Ok(());
        };
        let Ok(mut event) = serde_json::from_str::<Value>(s) else {
            return Ok(());
        };
        let kind = event["type"].as_str().unwrap_or_default().to_string();
        if kind == "done" {
            return self.finish().await;
        }
        if kind == "partial" || kind == "final" {
            event["segmentId"] = self.segment.clone().into();
            let start_ms = self.segment_start_ms;
            event["startMs"] = start_ms.into();
            if kind == "final" {
                let text = event["text"].as_str().unwrap_or_default().to_string();
                let end = event["endMs"]
                    .as_u64()
                    .map(|ms| ms * SAMPLE_RATE as u64 / 1000);
                let audio = utterance(&self.audio, self.cut, end);
                if let Some((_, cut)) = &audio {
                    self.cut = *cut;
                }
                // Speech timing is independent of packet rounding/preroll
                // used to cut the audio for the second pass.
                self.segment_start_ms = event["endMs"]
                    .as_u64()
                    .unwrap_or(self.cut * 1000 / u64::from(SAMPLE_RATE))
                    .max(start_ms);
                let revise = self.engine.cfg.corrector_url.is_some()
                    && self.jobs.len() < 2
                    && audio.as_ref().is_some_and(|(a, _)| !a.is_empty())
                    && !text.is_empty();
                event["deferTranslation"] = revise.into();
                if revise {
                    let id = self.segment.clone();
                    let mut context = self.engine.usage_context.clone();
                    context.operation_id = id.clone();
                    let engine = self.engine.scoped(context, "caption_correction");
                    let original = text.clone();
                    let audio = audio.unwrap().0;
                    let mut context = format!("{}{}", self.keywords, self.context);
                    if context.len() > 4096 {
                        let mut end = 4096;
                        while !context.is_char_boundary(end) {
                            end -= 1;
                        }
                        context.truncate(end);
                    }
                    self.pending.insert(id.clone(), (text.clone(), start_ms));
                    self.jobs.spawn(async move {
                        let result = engine.correct(&audio, &context).await;
                        let text = match result {
                            Ok(s) if !s.trim().is_empty() => s,
                            _ => {
                                tracing::warn!(
                                    "caption correction unavailable; keeping streaming result"
                                );
                                original
                            }
                        };
                        (id, text)
                    });
                }
                self.context.push_str(&text);
                self.context = self
                    .context
                    .chars()
                    .rev()
                    .take(1000)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                self.segment = uuid::Uuid::new_v4().to_string();
            }
        }
        self.socket
            .send(ClientFrame::Text(event.to_string().into()))
            .await?;
        Ok(())
    }
    async fn revision(&mut self, id: String, text: String) -> anyhow::Result<()> {
        let start_ms = self.pending.remove(&id).map_or(0, |(_, start)| start);
        self.socket
            .send(ClientFrame::Text(
                json!({"type":"revised","segmentId":id,"text":text,"startMs":start_ms,"deferTranslation":false})
                    .to_string()
                    .into(),
            ))
            .await?;
        Ok(())
    }
    async fn finish(&mut self) -> anyhow::Result<()> {
        if self.done {
            return Ok(());
        }
        while let Some(result) = self.jobs.join_next().await {
            if let Ok((id, text)) = result {
                self.revision(id, text).await?;
            }
        }
        let pending = self.pending.clone();
        for (id, (text, _)) in pending {
            self.revision(id, text).await?;
        }
        self.socket
            .send(ClientFrame::Text(json!({"type":"done"}).to_string().into()))
            .await?;
        self.done = true;
        Ok(())
    }
}

/// Reframe only the requested audio interval, retaining 80 ms of decoder
/// preroll. No audio decoding or re-encoding occurs in the cloud AI service.
fn utterance(bytes: &[u8], start: u64, end: Option<u64>) -> Option<(Vec<u8>, u64)> {
    let mut reader = ogg::reading::PacketReader::new(Cursor::new(bytes));
    let header = reader.read_packet().ok()??;
    let h = &header.data;
    if h.len() != 19 || &h[..9] != b"OpusHead\x01" || h[18] != 0 {
        return None;
    }
    let original_skip = u16::from_le_bytes([h[10], h[11]]) as u64;
    let mut head = OpusHead {
        channels: h[9],
        pre_skip: 0,
        input_sample_rate: u32::from_le_bytes(h[12..16].try_into().ok()?),
        output_gain: i16::from_le_bytes(h[16..18].try_into().ok()?),
    };
    if !reader.read_packet().ok()??.data.starts_with(b"OpusTags") {
        return None;
    }
    let target_start = start + original_skip;
    let target_end = end.map(|e| e + original_skip).unwrap_or(u64::MAX);
    let preroll = target_start.saturating_sub(3840);
    let mut position = 0;
    let mut first = None;
    let mut packets = Vec::new();
    while let Some(packet) = reader.read_packet().ok()? {
        let duration = woom_audio::packet_samples(&packet.data).ok()? as u64;
        let next = position + duration;
        if next > preroll && position < target_end {
            first.get_or_insert(position);
            packets.push(packet.data);
        }
        position = next;
        if position >= target_end {
            break;
        }
    }
    let cut = position.saturating_sub(original_skip);
    if cut <= start || cut - start > 30 * SAMPLE_RATE as u64 {
        return None;
    }
    head.pre_skip = u16::try_from(target_start.saturating_sub(first?)).ok()?;
    let audio = woom_audio::mux_packets(&head, packets.iter().map(Vec::as_slice)).ok()?;
    Some((audio, cut))
}
pub async fn serve_asr(socket: WebSocket, state: Engine) {
    serve_asr_with_hints(socket, state, None).await;
}
pub(crate) async fn serve_asr_with_hints(
    socket: WebSocket,
    state: Engine,
    hints: Option<crate::SpeechHints>,
) {
    let state = state.speech_selected();
    let mut client = Emitter::new(socket, state.clone());
    let Some(Ok(ClientFrame::Text(start))) = client.socket.recv().await else {
        return;
    };
    let Ok(options) = serde_json::from_str::<Value>(&start) else {
        let _ = client
            .send(ClientFrame::Text(
                json!({"type":"error","message":"invalid start message"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };
    if options["type"] != "start"
        || options["sampleRate"] != 48000
        || options["channels"] != 1
        || options["format"] != "ogg/opus"
    {
        let _ = client
            .send(ClientFrame::Text(
                json!({"type":"error","message":"need Ogg/Opus 48 kHz mono"})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    }
    let hints = hints
        .unwrap_or_else(|| crate::SpeechHints {
            meeting_id: options["meetingId"].as_str().unwrap_or_default().into(),
            keywords: options["keywords"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .take(32)
                        .collect()
                })
                .unwrap_or_default(),
        })
        .normalized();
    client.keywords = if hints.keywords.is_empty() {
        String::new()
    } else {
        format!("Meeting terminology: {}.\n", hints.keywords.join(", "))
    };
    let mut primary_attempt = if state.cfg.caption_stt_provider == CaptionSttProvider::Qwen {
        state
            .begin_attempt("qwen", &state.cfg.realtime_asr_model)
            .await
    } else {
        None
    };
    let qwen = if state.cfg.caption_stt_provider == CaptionSttProvider::Qwen {
        Some(open_qwen_stream(&state, &hints).await)
    } else {
        None
    };
    let mut attempt = if qwen.as_ref().is_some_and(|r| r.is_ok()) {
        primary_attempt.take()
    } else {
        if let Some(a) = primary_attempt.take() {
            let _ = a.finish("failed").await;
        }
        if state.cfg.caption_stt_fallback_ws_url.is_some() {
            state
                .begin_attempt("local", &state.cfg.local_asr_model)
                .await
        } else {
            None
        }
    };
    let mut provider_completed = false;
    let (mut provider, qwen_task_id, qwen_mode) = match qwen {
        Some(Ok((provider, task_id))) => (provider, Some(task_id), true),
        result => {
            if let Some(Err(error)) = result {
                tracing::warn!("Qwen realtime unavailable; trying sherpa fallback: {error}");
            }
            let Some(url) = state.cfg.caption_stt_fallback_ws_url.as_deref() else {
                let _ = client
                    .send(ClientFrame::Text(
                        json!({"type":"error","message":"ASR provider unavailable"})
                            .to_string()
                            .into(),
                    ))
                    .await;
                return;
            };
            match connect_async(url).await {
                Ok((mut provider, _)) => {
                    if provider
                        .send(ProviderFrame::Text(start.to_string().into()))
                        .await
                        .is_err()
                    {
                        let _ = client
                            .send(ClientFrame::Text(
                                json!({"type":"error","message":"local ASR unavailable"})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        return;
                    }
                    match tokio::time::timeout(std::time::Duration::from_secs(10), provider.next())
                        .await
                    {
                        Ok(Some(Ok(ProviderFrame::Text(ready))))
                            if serde_json::from_str::<Value>(&ready)
                                .ok()
                                .is_some_and(|v| v["type"] == "ready") =>
                        {
                            if let Some(a) = &mut attempt {
                                if let Ok(payload) = serde_json::from_str::<Value>(&ready) {
                                    a.response(&payload, None);
                                }
                            }
                            tracing::info!(provider = "sherpa", "live ASR provider connected");
                            (provider, None, false)
                        }
                        _ => {
                            let _ = client
                                .send(ClientFrame::Text(
                                    json!({"type":"error","message":"local ASR unavailable"})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            return;
                        }
                    }
                }
                Err(_) => {
                    let _ = client
                        .send(ClientFrame::Text(
                            json!({"type":"error","message":"ASR provider unavailable"})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    return;
                }
            }
        }
    };
    if let Some(a) = &mut attempt {
        a.record.provider_request_id = qwen_task_id.clone().unwrap_or_default();
        let _ = a.checkpoint().await;
    }
    if client
        .send(ClientFrame::Text(
            json!({"type":"ready"}).to_string().into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let caption_started = tokio::time::Instant::now();
    if let Some(attempt) = &mut attempt {
        attempt.record.started_at_ms = woom_usage::now_ms();
    }
    let mut submitted_audio = SubmittedAudio::new();
    checkpoint_live_usage(
        &mut attempt,
        &caption_started,
        submitted_audio.duration_ms(),
    );
    let mut usage_tick = tokio::time::interval_at(
        caption_started + USAGE_CHECKPOINT_INTERVAL,
        USAGE_CHECKPOINT_INTERVAL,
    );
    usage_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut current_text = String::new();
    loop {
        tokio::select! {
            _ = usage_tick.tick() => {
                checkpoint_live_usage(&mut attempt, &caption_started, submitted_audio.duration_ms());
            }
            incoming = client.socket.recv() => {
                match incoming {
                    Some(Ok(ClientFrame::Binary(bytes))) => {
                        if client.audio.len().saturating_add(bytes.len()) > 8 * 1024 * 1024 {
                            let _=client.send(ClientFrame::Text(json!({"type":"error","message":"ASR task audio exceeds 8 MiB"}).to_string().into())).await;
                            break;
                        }
                        client.audio.extend_from_slice(&bytes);
                        submitted_audio.push(&bytes);
                        let frame = ProviderFrame::Binary(bytes);
                        if provider.send(frame).await.is_err() { break; }
                    }
                    Some(Ok(ClientFrame::Text(text))) => {
                        if serde_json::from_str::<Value>(&text).ok().is_some_and(|v| v["type"] == "stop") {
                            if qwen_mode {
                                let task_id = qwen_task_id.as_deref().unwrap_or_default();
                                let _ = provider.send(ProviderFrame::Text(json!({"header":{"action":"finish-task","task_id":task_id,"streaming":"duplex"},"payload":{"input":{}}}).to_string().into())).await;
                            } else {
                                let _ = provider.send(ProviderFrame::Text(text.to_string().into())).await;
                            }
                            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                                loop {
                                    let Some(Ok(frame)) = provider.next().await else { break };
                                    let ProviderFrame::Text(frame) = frame else { continue };
                                    let Ok(event) = serde_json::from_str::<Value>(&frame) else { continue };
                                    if !qwen_mode {
                                        match event["type"].as_str().unwrap_or_default() {
                                            "done" => {provider_completed=true;break},
                                            "partial" => current_text = event["text"].as_str().unwrap_or_default().to_string(),
                                            "final" => current_text.clear(),
                                            _ => {}
                                        }
                                        if client.send(ClientFrame::Text(frame.to_string().into())).await.is_err() { break; }
                                        continue;
                                    }
                                    capture_usage(&mut attempt,&event,qwen_task_id.as_deref());
                                    let name = event["header"]["event"].as_str().unwrap_or_default();
                                    if name=="task-finished" {provider_completed=true;}
                                    if name == "task-finished" || name == "task-failed" { break; }
                                    if name != "result-generated" { continue; }
                                    let sentence = &event["payload"]["output"]["sentence"];
                                    if sentence["heartbeat"] == true { continue; }
                                    let text = sentence["text"].as_str().unwrap_or_default().trim();
                                    if text.is_empty() { continue; }
                                    current_text = text.to_string();
                                    let kind = if sentence["sentence_end"] == true { "final" } else { "partial" };
                                    if client.send(ClientFrame::Text(json!({"type":kind,"text":text,"endMs":sentence["end_time"]}).to_string().into())).await.is_err() { break; }
                                    if kind == "final" { current_text.clear(); }
                                }
                            }).await;
                            if !current_text.is_empty() {
                                let _ = client.send(ClientFrame::Text(json!({"type":"final","text":current_text}).to_string().into())).await;
                            }
                            let _ = client.send(ClientFrame::Text(json!({"type":"done"}).to_string().into())).await;
                            break;
                        }
                    }
                    Some(Ok(ClientFrame::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            revision = client.jobs.join_next(), if !client.jobs.is_empty() => {
                if let Some(Ok((id,text)))=revision { let _=client.revision(id,text).await; }
            }
            response = provider.next() => {
                match response {
                    Some(Ok(ProviderFrame::Text(text))) if qwen_mode => {
                        let Ok(event) = serde_json::from_str::<Value>(&text) else { continue };
                        capture_usage(&mut attempt,&event,qwen_task_id.as_deref());
                        if event["header"]["event"]=="task-finished" {provider_completed=true;}
                        let name = event["header"]["event"].as_str().unwrap_or_default();
                        if name == "task-failed" { break; }
                        if name == "task-finished" {
                            if !current_text.is_empty() {
                                let _ = client.send(ClientFrame::Text(json!({"type":"final","text":current_text}).to_string().into())).await;
                                current_text.clear();
                            }
                            break;
                        }
                        if name != "result-generated" { continue; }
                        let sentence = &event["payload"]["output"]["sentence"];
                        if sentence["heartbeat"] == true { continue; }
                        let text = sentence["text"].as_str().unwrap_or_default().trim();
                        if text.is_empty() { continue; }
                        current_text = text.to_string();
                        let kind = if sentence["sentence_end"] == true { "final" } else { "partial" };
                        if client.send(ClientFrame::Text(json!({"type":kind,"text":text,"endMs":sentence["end_time"]}).to_string().into())).await.is_err() { break; }
                        if kind == "final" { current_text.clear(); }
                    }
                    Some(Ok(ProviderFrame::Text(text))) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            if value["type"]=="done" {provider_completed=true;}
                            match value["type"].as_str().unwrap_or_default() {
                                "partial" => current_text = value["text"].as_str().unwrap_or_default().to_string(),
                                "final" => current_text.clear(),
                                _ => {}
                            }
                        }
                        if client.send(ClientFrame::Text(text.to_string().into())).await.is_err() { break; }
                    }
                    Some(Ok(ProviderFrame::Binary(bytes))) => {
                        if client.send(ClientFrame::Binary(bytes)).await.is_err() { break; }
                    }
                    Some(Ok(ProviderFrame::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    let _ = provider.close(None).await;
    if let Some(mut a) = attempt.take() {
        update_live_usage(&mut a, &caption_started, submitted_audio.duration_ms());
        if !qwen_mode && provider_completed {
            let ms = submitted_audio.duration_ms();
            a.record.measurements.insert("audio.input.ms".into(), ms);
            a.record.completeness = "complete".into();
        }
        if !provider_completed {
            a.record.completeness = "incomplete".into();
        }
        let _ = a
            .finish(if provider_completed {
                "completed"
            } else {
                "interrupted"
            })
            .await;
    }
    let _ = client.finish().await;
}

async fn open_qwen_stream(
    state: &Engine,
    hints: &crate::SpeechHints,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        String,
    ),
    String,
> {
    let key = state
        .cfg
        .qwen_api_key
        .as_deref()
        .ok_or("ai.qwen_api_key is not configured")?;
    let url = state.cfg.realtime_asr_ws_url.clone().unwrap_or_else(|| {
        if let Some(base) = state.cfg.qwen_url.as_deref() {
            if let Ok(parsed) = reqwest::Url::parse(base) {
                if let Some(host) = parsed.host_str() {
                    return format!("wss://{host}/api-ws/v1/inference");
                }
            }
        }
        "wss://dashscope.aliyuncs.com/api-ws/v1/inference".to_string()
    });
    let mut request = url
        .into_client_request()
        .map_err(|_| "invalid Qwen realtime URL")?;
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("bearer {key}")
            .parse()
            .map_err(|_| "invalid Qwen API key header")?,
    );
    let (mut ws, _) = connect_async(request)
        .await
        .map_err(|_| "connect Qwen realtime websocket")?;
    let task_id = uuid::Uuid::new_v4().simple().to_string();
    let mut parameters = json!({"sample_rate":48000,"format":"opus"});
    if let Some(id) = state.vocabulary_id(&hints.meeting_id).await {
        parameters["vocabulary_id"] = id.into();
    }
    ws.send(ProviderFrame::Text(json!({
        "header":{"action":"run-task","task_id":task_id,"streaming":"duplex"},
        "payload":{"task_group":"audio","task":"asr","function":"recognition","model":state.cfg.realtime_asr_model,
        "parameters":parameters,"input":{}}
    }).to_string().into())).await.map_err(|_| "start Qwen realtime task")?;
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(15), ws.next())
            .await
            .map_err(|_| "Qwen realtime task start timed out")?
            .ok_or("Qwen realtime connection closed")?
            .map_err(|_| "Qwen realtime task failed to start")?;
        if let ProviderFrame::Text(text) = frame {
            let event: Value =
                serde_json::from_str(&text).map_err(|_| "invalid Qwen realtime event")?;
            match event["header"]["event"].as_str().unwrap_or_default() {
                "task-started" => return Ok((ws, task_id)),
                "task-failed" => return Err("Qwen realtime task failed to start".into()),
                _ => {}
            }
        }
    }
}

fn capture_usage(attempt: &mut Option<woom_usage::Attempt>, event: &Value, task: Option<&str>) {
    let Some(a) = attempt else {
        return;
    };
    if !event["payload"]["usage"].is_object() {
        return;
    }
    a.response(&json!({"usage":event["payload"]["usage"]}), task);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn live_usage_separates_caption_elapsed_time_from_audio_duration() {
        let meter = woom_usage::Meter::open(":memory:", None).unwrap();
        let mut attempt = meter
            .begin(Default::default(), "realtime_asr", "local", "test")
            .await
            .unwrap();
        let started = tokio::time::Instant::now() - std::time::Duration::from_millis(1250);
        let packets: Vec<Vec<u8>> = (0..20).map(|_| vec![0xf8, 0xff, 0xfe]).collect();
        let audio =
            woom_audio::mux_packets(&OpusHead::default(), packets.iter().map(Vec::as_slice))
                .unwrap();
        let mut submitted = SubmittedAudio::new();
        submitted.push(&audio);
        update_live_usage(&mut attempt, &started, submitted.duration_ms());
        assert!(attempt.record.measurements["caption.active.ms"] >= 1200);
        assert_eq!(attempt.record.measurements["audio.submitted.ms"], 400);
        attempt.finish("completed").await.unwrap();
    }

    #[test]
    fn submitted_audio_matches_full_parse_with_fragmented_input() {
        let packets: Vec<Vec<u8>> = (0..20).map(|_| vec![0xf8, 0xff, 0xfe]).collect();
        let audio =
            woom_audio::mux_packets(&OpusHead::default(), packets.iter().map(Vec::as_slice))
                .unwrap();
        let mut submitted = SubmittedAudio::new();
        for byte in audio.chunks(1) {
            submitted.push(byte);
        }
        assert_eq!(submitted.duration_ms(), crate::providers::audio_ms(&audio));
        assert_eq!(submitted.duration_ms(), 400);
        assert!(submitted.pending.is_empty());
        assert!(submitted.reader.get_ref().get_ref().is_empty());
        submitted.push(&[]);
        assert_eq!(submitted.duration_ms(), 400);
    }

    #[test]
    fn utterance_cuts_preserve_packets_and_exclude_preroll_from_duration() {
        let packets: Vec<Vec<u8>> = (0..20).map(|_| vec![0xf8, 0xff, 0xfe]).collect();
        let bytes =
            woom_audio::mux_packets(&OpusHead::default(), packets.iter().map(Vec::as_slice))
                .unwrap();
        let (first, cut) = utterance(&bytes, 0, Some(120 * 48)).unwrap();
        let (second, end) = utterance(&bytes, cut, None).unwrap();
        assert_eq!(cut, 120 * 48);
        assert_eq!(end, 400 * 48);
        assert_eq!(woom_audio::validate_ogg(&first, 30).unwrap(), 120 * 48);
        assert_eq!(woom_audio::validate_ogg(&second, 30).unwrap(), 280 * 48);
        assert!(utterance(&bytes, end, None).is_none());
        assert!(utterance(b"not Ogg", 0, None).is_none());
    }
}
