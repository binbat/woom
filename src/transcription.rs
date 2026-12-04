//! Post-meeting audio transcription from Live777's fragmented DASH recordings.

use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::{
    api::AppState,
    model::{Record, RecordingInfo},
};

const MAX_RECORDING_BYTES: usize = 512 * 1024 * 1024;
const MAX_SEGMENTS: usize = 720;
const PCM_CHUNK_BYTES: usize = 16_000 * 2 * 25;
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);

pub async fn transcribe_recordings(state: &AppState, record: &Record) -> Result<String, String> {
    let mut outputs = Vec::new();
    for recording in &record.recordings {
        if !valid_record_dir(&recording.record_dir) {
            return Err("recording path is invalid".into());
        }
        let pcm = load_recording_pcm(state, recording).await?;
        let mut chunks = Vec::new();
        for chunk in pcm.chunks(PCM_CHUNK_BYTES) {
            if chunk.is_empty() {
                continue;
            }
            chunks.push(transcribe_audio_chunk(state, &wav_from_pcm(chunk)).await?);
        }
        let transcript = chunks
            .into_iter()
            .filter(|chunk| !chunk.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !transcript.is_empty() {
            outputs.push(format!("{}: {}", recording.name, transcript));
        }
    }
    if outputs.is_empty() {
        return Err("no speech was recognized in the meeting recordings".into());
    }
    Ok(outputs.join("\n\n"))
}

async fn load_recording_pcm(
    state: &AppState,
    recording: &RecordingInfo,
) -> Result<Vec<u8>, String> {
    let root = state.cfg.live777_url.trim_end_matches('/');
    let prefix = format!("{}/api/record/object/{}/", root, recording.record_dir);
    let manifest = fetch_live777(state, &format!("{}manifest.mpd", prefix)).await?;
    let manifest = String::from_utf8(manifest).map_err(|_| "recording manifest is invalid")?;
    let audio = parse_audio_template(&manifest)?;
    if audio.segments == 0 || audio.segments > MAX_SEGMENTS {
        return Err("recording has no audio segments or exceeds the transcription limit".into());
    }

    let mut fragmented_mp4 =
        fetch_live777(state, &format!("{}{}", prefix, audio.initialization)).await?;
    for number in audio.start_number..audio.start_number + audio.segments as u64 {
        let media = audio
            .media
            .replace("$Number%04d$", &format!("{number:04}"))
            .replace("$Number$", &number.to_string());
        let bytes = fetch_live777(state, &format!("{prefix}{media}")).await?;
        if fragmented_mp4.len().saturating_add(bytes.len()) > MAX_RECORDING_BYTES {
            return Err("recording is too large to transcribe".into());
        }
        fragmented_mp4.extend_from_slice(&bytes);
    }

    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "mp4",
            "-i",
            "pipe:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "audio decoder is unavailable (install ffmpeg)".to_string())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "audio decoder input is unavailable".to_string())?;
    stdin
        .write_all(&fragmented_mp4)
        .await
        .map_err(|_| "recording could not be decoded".to_string())?;
    drop(stdin);
    let output = child
        .wait_with_output()
        .await
        .map_err(|_| "audio decoder failed".to_string())?;
    if !output.status.success() || output.stdout.is_empty() {
        tracing::warn!("ffmpeg failed to decode a meeting recording");
        return Err("recording audio could not be decoded".into());
    }
    Ok(output.stdout)
}

async fn fetch_live777(state: &AppState, url: &str) -> Result<Vec<u8>, String> {
    let mut request = state.http.get(url).timeout(Duration::from_secs(60));
    if !state.cfg.live777_token.is_empty() {
        request = request.bearer_auth(&state.cfg.live777_token);
    }
    let mut response = request
        .send()
        .await
        .map_err(|_| "could not read meeting recording from Live777".to_string())?;
    if !response.status().is_success() {
        tracing::warn!("Live777 recording fetch returned {}", response.status());
        return Err("meeting recording is not available from Live777".into());
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RECORDING_BYTES as u64)
    {
        return Err("recording object exceeds the transcription size limit".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "could not read meeting recording from Live777".to_string())?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_RECORDING_BYTES {
            return Err("recording object exceeds the transcription size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

struct AudioTemplate {
    initialization: String,
    media: String,
    start_number: u64,
    segments: usize,
}

fn parse_audio_template(manifest: &str) -> Result<AudioTemplate, String> {
    let audio_start = manifest
        .find("contentType=\"audio\"")
        .ok_or_else(|| "recording has no audio track".to_string())?;
    let open = manifest[..audio_start]
        .rfind("<AdaptationSet")
        .ok_or_else(|| "recording audio manifest is invalid".to_string())?;
    let close = manifest[audio_start..]
        .find("</AdaptationSet>")
        .map(|offset| audio_start + offset)
        .ok_or_else(|| "recording audio manifest is incomplete".to_string())?;
    let adaptation = &manifest[open..close];
    let template_start = adaptation
        .find("<SegmentTemplate")
        .ok_or_else(|| "recording audio segments are unavailable".to_string())?;
    let template_end = adaptation[template_start..]
        .find('>')
        .map(|offset| template_start + offset + 1)
        .ok_or_else(|| "recording audio template is invalid".to_string())?;
    let template = &adaptation[template_start..template_end];
    let initialization = xml_attribute(template, "initialization")
        .ok_or_else(|| "recording audio initialization is missing".to_string())?;
    let media = xml_attribute(template, "media")
        .ok_or_else(|| "recording audio segment template is missing".to_string())?;
    if !valid_media_name(&initialization) || !valid_media_name(&media) {
        return Err("recording audio segment path is invalid".into());
    }
    let start_number = xml_attribute(template, "startNumber")
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let timeline_start = adaptation[template_end..]
        .find("<SegmentTimeline")
        .map(|offset| template_end + offset)
        .ok_or_else(|| "recording audio timeline is missing".to_string())?;
    let timeline_end = adaptation[timeline_start..]
        .find("</SegmentTimeline>")
        .map(|offset| timeline_start + offset)
        .ok_or_else(|| "recording audio timeline is incomplete".to_string())?;
    let segments = adaptation[timeline_start..timeline_end]
        .matches("<S ")
        .count();
    Ok(AudioTemplate {
        initialization,
        media,
        start_number,
        segments,
    })
}

fn xml_attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(tag[start..end].to_string())
}

fn valid_record_dir(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
}

fn valid_media_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.%$".contains(&byte))
}

pub(crate) fn wav_from_pcm(pcm: &[u8]) -> Vec<u8> {
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36_u32 + pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&32_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

async fn transcribe_audio_chunk(state: &AppState, wav: &[u8]) -> Result<String, String> {
    let mut primary_error = None;
    if let (Some(url), Some(model)) = (
        state.cfg.minutes_url.as_deref(),
        Some(state.cfg.asr_model.as_str()),
    ) {
        match call_qwen_asr(state, url, model, wav).await {
            Ok(text) => return Ok(text),
            Err(error) => primary_error = Some(error),
        }
    }
    if let (Some(url), Some(key)) = (
        state.cfg.minutes_fallback_url.as_deref(),
        state.cfg.minutes_fallback_api_key.as_deref(),
    ) {
        tracing::warn!("primary post-meeting ASR failed; trying DeepSeek fallback");
        return call_deepseek_asr(state, url, key, &state.cfg.asr_fallback_model, wav).await;
    }
    Err(primary_error.unwrap_or_else(|| "post-meeting ASR is not configured".into()))
}

async fn call_qwen_asr(
    state: &AppState,
    base_url: &str,
    model: &str,
    wav: &[u8],
) -> Result<String, String> {
    let audio = base64::engine::general_purpose::STANDARD.encode(wav);
    let body = json!({
        "model": model,
        "messages": [{
            "role": "user",
            "content": [{
                "type": "input_audio",
                "input_audio": { "data": format!("data:audio/wav;base64,{audio}") }
            }]
        }],
        "stream": false
    });
    let mut request = state
        .http
        .post(format!(
            "{}/chat/completions",
            base_url.trim_end_matches('/')
        ))
        .timeout(TRANSCRIBE_TIMEOUT)
        .json(&body);
    if let Some(key) = state.cfg.minutes_api_key.as_deref() {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Qwen audio transcription request failed".to_string())?;
    if !response.status().is_success() {
        tracing::warn!("Qwen audio transcription returned {}", response.status());
        return Err("Qwen audio transcription failed".into());
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Qwen audio transcription response was invalid".to_string())?;
    response_text(&payload).ok_or_else(|| "Qwen returned no transcript".into())
}

async fn call_deepseek_asr(
    state: &AppState,
    base_url: &str,
    api_key: &str,
    model: &str,
    wav: &[u8],
) -> Result<String, String> {
    let boundary = format!("woom-{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = state
        .http
        .post(format!("{}/tools/asr", base_url.trim_end_matches('/')))
        .timeout(TRANSCRIBE_TIMEOUT)
        .bearer_auth(api_key)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|_| "DeepSeek audio transcription request failed".to_string())?;
    if !response.status().is_success() {
        tracing::warn!(
            "DeepSeek audio transcription returned {}",
            response.status()
        );
        return Err("DeepSeek audio transcription failed".into());
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "DeepSeek audio transcription response was invalid".to_string())?;
    response_text(&payload).ok_or_else(|| "DeepSeek returned no transcript".into())
}

fn response_text(payload: &Value) -> Option<String> {
    if let Some(text) = payload["text"].as_str() {
        return Some(text.trim().to_string());
    }
    let content = &payload["choices"].as_array()?.first()?["message"]["content"];
    let text = if let Some(text) = content.as_str() {
        text.to_string()
    } else {
        content
            .as_array()?
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect()
    };
    Some(text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use crate::{config::Config, events, store::Store};
    use axum::{
        body::Bytes, extract::State, http::HeaderMap, response::IntoResponse, routing::post, Json,
        Router,
    };

    #[test]
    fn reads_audio_adaptation_set_template_and_timeline() {
        let manifest = r#"<MPD><Period>
          <AdaptationSet contentType="video"><SegmentTemplate media="v_seg_$Number%04d$.m4s" /></AdaptationSet>
          <AdaptationSet contentType="audio"><Representation><SegmentTemplate initialization="a_init.m4s" media="a_seg_$Number%04d$.m4s" startNumber="3" /><SegmentTimeline><S t="0" d="480000" /><S t="480000" d="480000" /></SegmentTimeline></Representation></AdaptationSet>
        </Period></MPD>"#;
        let parsed = parse_audio_template(manifest).unwrap();
        assert_eq!(parsed.initialization, "a_init.m4s");
        assert_eq!(parsed.media, "a_seg_$Number%04d$.m4s");
        assert_eq!(parsed.start_number, 3);
        assert_eq!(parsed.segments, 2);
    }

    #[test]
    fn wraps_pcm_in_a_mono_16khz_wav_container() {
        let wav = wav_from_pcm(&[1, 2, 3, 4]);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(&wav[44..], &[1, 2, 3, 4]);
    }

    #[test]
    fn rejects_recording_paths_with_url_control_characters() {
        assert!(valid_record_dir("stream-id/1762842203"));
        assert!(!valid_record_dir("../secret"));
        assert!(!valid_record_dir("stream?id=secret"));
        assert!(valid_media_name("a_seg_$Number%04d$.m4s"));
        assert!(!valid_media_name("../manifest.mpd"));
    }

    async fn reject_qwen() -> axum::http::StatusCode {
        axum::http::StatusCode::BAD_GATEWAY
    }

    async fn accept_deepseek(
        State(hits): State<Arc<AtomicUsize>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        if headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some("Bearer deepseek-secret")
            || !String::from_utf8_lossy(&body).contains("filename=\"audio.wav\"")
            || !String::from_utf8_lossy(&body).contains("deepseek-asr")
        {
            return axum::http::StatusCode::BAD_REQUEST.into_response();
        }
        hits.fetch_add(1, Ordering::SeqCst);
        Json(json!({ "text": "recognized speech" })).into_response()
    }

    #[tokio::test]
    async fn post_meeting_asr_falls_back_from_qwen_to_deepseek() {
        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/v1/chat/completions", post(reject_qwen))
            .route("/v1/tools/asr", post(accept_deepseek))
            .with_state(hits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base_url = format!("http://{address}/v1");
        let cfg = Config {
            secret: "test-secret-0123456789abcdef0123456789".to_string(),
            port: "0".to_string(),
            live777_url: "http://127.0.0.1:9".to_string(),
            live777_token: String::new(),
            log_read_token: None,
            caption_token: None,
            minutes_url: Some(base_url.clone()),
            minutes_model: Some("qwen-plus".to_string()),
            minutes_api_key: Some("qwen-secret".to_string()),
            asr_model: "qwen3-asr-flash".to_string(),
            minutes_fallback_url: Some(base_url),
            minutes_fallback_model: Some("deepseek-chat".to_string()),
            minutes_fallback_api_key: Some("deepseek-secret".to_string()),
            asr_fallback_model: "deepseek-asr".to_string(),
            realtime_asr_model: "fun-asr-realtime".to_string(),
            realtime_asr_ws_url: None,
            realtime_asr_format: "pcm".to_string(),
            caption_stt_fallback_ws_url: None,
            caption_correction_model: "qwen3-asr-flash".to_string(),
            admin_user: None,
            admin_password: None,
            events_cable: false,
            data_file: PathBuf::from(":memory:"),
        };
        let state = AppState::new(Arc::new(Store::memory()), events::new_bus(), cfg);
        let transcript = transcribe_audio_chunk(&state, &wav_from_pcm(&[0; 320]))
            .await
            .unwrap();
        assert_eq!(transcript, "recognized speech");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        task.abort();
    }
}
