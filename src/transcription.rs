//! Post-meeting audio transcription from Live777's fragmented DASH recordings.

use std::time::Duration;

#[cfg(test)]
use serde_json::{json, Value};
use woom_audio::{OpusBuffer, SAMPLE_RATE};

use crate::{
    api::AppState,
    model::{AudioTranscriptSegment, Record, RecordingInfo},
};

const MAX_RECORDING_BYTES: usize = 512 * 1024 * 1024;
const MAX_SEGMENTS: usize = 720;
// Providers return plain text rather than word timestamps. Five-second windows
// bound ordering uncertainty when several participants speak simultaneously.
const CHUNK_SAMPLES: u64 = SAMPLE_RATE as u64 * 5;

pub async fn transcribe_recordings(
    state: &AppState,
    record: &Record,
) -> Result<(String, Vec<AudioTranscriptSegment>), String> {
    transcribe_recordings_inner(state, record, None).await
}

pub async fn transcribe_recordings_with_job(
    state: &AppState,
    record: &Record,
    job_id: &str,
) -> Result<(String, Vec<AudioTranscriptSegment>), String> {
    transcribe_recordings_inner(state, record, Some(job_id)).await
}

async fn transcribe_recordings_inner(
    state: &AppState,
    record: &Record,
    job_id: Option<&str>,
) -> Result<(String, Vec<AudioTranscriptSegment>), String> {
    let mut segments = Vec::new();
    let context = if record.asr_keywords.is_empty() {
        String::new()
    } else {
        format!("Meeting terminology: {}", record.asr_keywords.join(", "))
    };
    for recording in &record.recordings {
        if !valid_record_dir(&recording.record_dir) {
            return Err("recording path is invalid".into());
        }
        let mut attributed = state.clone();
        attributed.ai = state.ai.scoped(
            crate::usage::context(&record.meeting_no, &recording.user_id, "transcription"),
            "transcription",
        );
        segments.extend(
            transcribe_recording(&attributed, recording, record.started_at, &context, job_id)
                .await?,
        );
    }
    segments.retain(|s| !s.text.trim().is_empty());
    segments.sort_by(|a, b| {
        (a.start_ms, a.end_ms, &a.user_id).cmp(&(b.start_ms, b.end_ms, &b.user_id))
    });
    let text = segments
        .iter()
        .map(|s| {
            format!(
                "[{:02}:{:02}] {}: {}",
                s.start_ms / 60_000,
                s.start_ms / 1000 % 60,
                s.name,
                s.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((text, segments))
}

async fn transcribe_recording(
    state: &AppState,
    recording: &RecordingInfo,
    meeting_start: i64,
    context: &str,
    job_id: Option<&str>,
) -> Result<Vec<AudioTranscriptSegment>, String> {
    let root = state.cfg.live777_url.trim_end_matches('/');
    let prefix = format!("{}/api/record/object/{}/", root, recording.record_dir);
    let manifest = fetch_live777(state, &format!("{}manifest.mpd", prefix)).await?;
    let manifest = String::from_utf8(manifest).map_err(|_| "recording manifest is invalid")?;
    let audio = parse_audio_template(&manifest)?;
    if audio.segments == 0 || audio.segments > MAX_SEGMENTS {
        return Err("recording has no audio segments or exceeds the transcription limit".into());
    }

    let init = fetch_live777(state, &format!("{}{}", prefix, audio.initialization)).await?;
    let recording_audio = crate::recording_audio::RecordingAudio::new(&init)?;
    let mut buffer = OpusBuffer::new(recording_audio.head.clone(), 30);
    let mut total_bytes = init.len();
    let mut transcripts = Vec::new();
    let mut origin = None;
    let mut chunk_start = None;
    let mut chunk_end = 0;
    let offset = recording.started_at.saturating_sub(meeting_start).max(0) as u64 * 1000;
    let segment = |start: u64, end: u64, text| AudioTranscriptSegment {
        user_id: recording.user_id.clone(),
        name: recording.name.clone(),
        start_ms: offset + start / 48,
        end_ms: offset + end / 48,
        text,
    };
    for number in audio.start_number..audio.start_number + audio.segments as u64 {
        let media = audio
            .media
            .replace("$Number%04d$", &format!("{number:04}"))
            .replace("$Number$", &number.to_string());
        let bytes = fetch_live777(state, &format!("{prefix}{media}")).await?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_RECORDING_BYTES {
            return Err("recording is too large to transcribe".into());
        }
        for (timestamp, packet) in recording_audio.timed_packets(&bytes)? {
            let base = *origin.get_or_insert(timestamp);
            let timestamp = timestamp.saturating_sub(base);
            // A gap belongs on the meeting timeline, not inside a concatenated
            // audio chunk. Flush before it and start a new independent chunk.
            if timestamp > chunk_end + 4800 {
                if let Some(start) = chunk_start.take() {
                    let ogg = buffer.take().map_err(|e| e.to_string())?;
                    let text =
                        transcribe_chunk(state, recording, job_id, start, &ogg, context).await?;
                    transcripts.push(segment(start, chunk_end, text));
                }
                buffer.clear();
            }
            chunk_start.get_or_insert(timestamp);
            chunk_end = timestamp
                + u64::from(woom_audio::packet_samples(packet).map_err(|e| e.to_string())?);
            buffer.push(packet).map_err(|error| error.to_string())?;
            if buffer.samples() >= CHUNK_SAMPLES {
                let ogg = buffer.take().map_err(|error| error.to_string())?;
                let start = chunk_start.take().unwrap();
                let text = transcribe_chunk(state, recording, job_id, start, &ogg, context).await?;
                transcripts.push(segment(start, chunk_end, text));
            }
        }
    }
    if buffer.samples() > 0 {
        let ogg = buffer.take().map_err(|error| error.to_string())?;
        let start = chunk_start.unwrap();
        let text = transcribe_chunk(state, recording, job_id, start, &ogg, context).await?;
        transcripts.push(segment(start, chunk_end, text));
    }
    Ok(transcripts)
}

async fn transcribe_chunk(
    state: &AppState,
    recording: &RecordingInfo,
    job_id: Option<&str>,
    start: u64,
    ogg: &[u8],
    context: &str,
) -> Result<String, String> {
    let key = format!("{}:{start}", recording.record_dir);
    if let Some(job_id) = job_id {
        if let Some(payload) = state
            .store
            .job_chunk(job_id, &key)
            .await
            .map_err(|error| error.to_string())?
        {
            if let Some(text) = payload["text"].as_str() {
                return Ok(text.to_string());
            }
        }
    }
    let text = state.ai.transcribe_with_context(ogg, context).await?;
    if let Some(job_id) = job_id {
        state
            .store
            .save_job_chunk(job_id, &key, serde_json::json!({"text": text}))
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(text)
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

#[cfg(test)]
async fn transcribe_audio_chunk(state: &AppState, ogg: &[u8]) -> Result<String, String> {
    state.ai.transcribe(ogg).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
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
            || !String::from_utf8_lossy(&body).contains("filename=\"audio.ogg\"")
            || String::from_utf8_lossy(&body).contains("name=\"model\"")
            || !body.windows(4).any(|bytes| bytes == b"OggS")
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
        let state = test_state(&base_url);
        let transcript = transcribe_audio_chunk(
            &state,
            &woom_audio::mux_packets(&Default::default(), [&[0xf8, 0xff, 0xfe][..]]).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(transcript, "recognized speech");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        task.abort();
    }
    #[tokio::test]
    async fn recorded_dash_audio_reaches_asr_as_independent_ogg() {
        use axum::{extract::Path, routing::get};
        async fn object(Path(name): Path<String>) -> axum::response::Response {
            let bytes: &[u8] = match name.as_str() {
                "manifest.mpd" => include_bytes!("../tests/fixtures/audio/manifest.mpd"),
                "init.mp4" => include_bytes!("../tests/fixtures/audio/init.mp4"),
                "segment-1.m4s" => include_bytes!("../tests/fixtures/audio/segment-1.m4s"),
                "segment-2.m4s" => include_bytes!("../tests/fixtures/audio/segment-2.m4s"),
                "segment-3.m4s" => include_bytes!("../tests/fixtures/audio/segment-3.m4s"),
                _ => return axum::http::StatusCode::NOT_FOUND.into_response(),
            };
            bytes.into_response()
        }
        async fn accept_ogg(Json(body): Json<Value>) -> Json<Value> {
            let data = body["messages"][0]["content"][0]["input_audio"]["data"]
                .as_str()
                .unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.strip_prefix("data:audio/ogg;base64,").unwrap())
                .unwrap();
            assert_eq!(bytes, include_bytes!("../tests/fixtures/audio/tone.ogg"));
            Json(json!({"choices":[{"message":{"content":"recognized tone"}}]}))
        }
        let app = Router::new()
            .route("/api/record/object/speaker/1/{name}", get(object))
            .route("/v1/chat/completions", post(accept_ogg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = test_state(&format!("http://{address}/v1"));
        let recording = RecordingInfo {
            stream_id: "speaker".into(),
            kind: crate::model::RecordingKind::Audio,
            minutes: false,
            transcription_only: false,
            user_id: "speaker".into(),
            name: "Speaker".into(),
            record_dir: "speaker/1".into(),
            started_at: 0,
            duration_secs: Some(1),
        };
        assert_eq!(
            transcribe_recording(&state, &recording, 0, "", None)
                .await
                .unwrap()
                .into_iter()
                .map(|s| s.text)
                .collect::<Vec<_>>(),
            vec!["recognized tone"]
        );
        task.abort();
    }

    #[tokio::test]
    async fn interleaves_recording_chunks_by_audio_time_instead_of_speaker() {
        for silence in [0, 1, 2] {
            use axum::{extract::Path, routing::get};
            use mp4_atom::{Encode, Mfhd, Moof, Tfdt, Tfhd, Traf, Trun, TrunEntry};
            let packet = [0xf8, 0xff, 0xfe];
            let mut moof = Moof {
                mfhd: Mfhd { sequence_number: 1 },
                traf: vec![Traf {
                    tfhd: Tfhd {
                        track_id: 1,
                        default_base_is_moof: true,
                        ..Default::default()
                    },
                    tfdt: Some(Tfdt {
                        base_media_decode_time: 0,
                    }),
                    trun: vec![Trun {
                        data_offset: Some(0),
                        samples: (0..510)
                            .map(|_| TrunEntry {
                                duration: Some(960),
                                size: Some(3),
                                ..Default::default()
                            })
                            .collect::<Vec<_>>()
                            .into(),
                    }],
                    ..Default::default()
                }],
            };
            let mut fragment = Vec::new();
            moof.encode(&mut fragment).unwrap();
            moof.traf[0].trun[0].data_offset = Some(fragment.len() as i32 + 8);
            fragment.clear();
            moof.encode(&mut fragment).unwrap();
            fragment.extend_from_slice(&(8u32 + 510 * 3).to_be_bytes());
            fragment.extend_from_slice(b"mdat");
            for _ in 0..510 {
                fragment.extend_from_slice(&packet);
            }
            let fragment = Arc::new(fragment);
            let calls = Arc::new(AtomicUsize::new(0));
            let hits = calls.clone();
            let app = Router::new()
            .route("/api/record/object/{speaker}/1/{name}", get(move |Path((_speaker,name)): Path<(String,String)>| {
                let fragment = fragment.clone();
                async move { match name.as_str() {
                    "manifest.mpd" => br#"<MPD><Period><AdaptationSet contentType="audio"><SegmentTemplate initialization="init.mp4" media="segment-$Number$.m4s"><SegmentTimeline><S t="0" d="489600" /></SegmentTimeline></SegmentTemplate></AdaptationSet></Period></MPD>"#.to_vec().into_response(),
                    "init.mp4" => include_bytes!("../tests/fixtures/audio/init.mp4").to_vec().into_response(),
                    "segment-1.m4s" => fragment.as_ref().clone().into_response(),
                    _ => axum::http::StatusCode::NOT_FOUND.into_response(),
                }}
            }))
            .route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
                let hits = hits.clone();
                async move {
                    assert!(body["messages"][0]["content"].as_str().unwrap().contains("Live777"));
                    let index = hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"choices":[{"message":{"content":if silence == 2 || (silence == 1 && index % 3 != 1) { String::new() } else { format!("chunk-{index}") }}}]}))
                }
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let state = test_state(&format!("http://{address}/v1"));
            let room = state.store.create_room("owner").await.unwrap().room_id;
            let no = state
                .store
                .join(&room, "owner", None, None)
                .await
                .unwrap()
                .value
                .meeting_no;
            state.store.end(&room, "owner").await.unwrap();
            let mut record = state
                .store
                .record_for_minutes(&room, &no, "owner")
                .await
                .unwrap();
            record.started_at = 100;
            record.asr_keywords = vec!["Live777".into()];
            record.recordings = [("alice", 100), ("bob", 102)]
                .into_iter()
                .map(|(id, start)| RecordingInfo {
                    stream_id: id.into(),
                    kind: crate::model::RecordingKind::Audio,
                    minutes: false,
                    transcription_only: false,
                    user_id: id.into(),
                    name: id.into(),
                    record_dir: format!("{id}/1"),
                    started_at: start,
                    duration_secs: Some(113 - start),
                })
                .collect();
            let (text, segments) = transcribe_recordings(&state, &record).await.unwrap();
            if silence == 2 {
                assert!(text.is_empty());
                assert!(segments.is_empty());
                assert_eq!(calls.load(Ordering::SeqCst), 6);
            } else if silence == 1 {
                assert_eq!(
                    segments
                        .iter()
                        .map(|s| (s.user_id.as_str(), s.text.as_str()))
                        .collect::<Vec<_>>(),
                    vec![("alice", "chunk-1"), ("bob", "chunk-4")]
                );
                assert_eq!(calls.load(Ordering::SeqCst), 6);
            } else {
                assert_eq!(
                    segments
                        .iter()
                        .map(|s| s.user_id.as_str())
                        .collect::<Vec<_>>(),
                    vec!["alice", "bob", "alice", "bob", "alice", "bob"]
                );
                assert_eq!(
                    segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
                    vec!["chunk-0", "chunk-3", "chunk-1", "chunk-4", "chunk-2", "chunk-5"]
                );
                assert_eq!(segments[0].start_ms, 0);
                assert_eq!(segments[1].start_ms, 2000);
                assert!(segments[2].start_ms >= 5000 && segments[2].start_ms < 5040);
                assert!(text.find("bob: chunk-3").unwrap() < text.find("alice: chunk-1").unwrap());
            }
            task.abort();
        }
    }

    fn test_state(base_url: &str) -> AppState {
        let cfg = Config {
            secret: "test-secret-0123456789abcdef0123456789".to_string(),
            port: "0".to_string(),
            live777_url: base_url.trim_end_matches("/v1").to_string(),
            live777_token: String::new(),
            log_read_token: None,
            agent_token: None,
            agent_public_url: None,
            caption_token: None,
            ai: woom_ai::Config {
                qwen_url: Some(base_url.to_string()),
                qwen_api_key: Some("qwen-secret".into()),
                deepseek_url: Some(base_url.to_string()),
                deepseek_api_key: Some("deepseek-secret".into()),
                minutes_url: Some(base_url.to_string()),
                minutes_model: Some("qwen-plus".to_string()),
                minutes_api_key: Some("qwen-secret".to_string()),
                asr_model: "qwen3-asr-flash".to_string(),
                minutes_fallback_url: Some(base_url.to_string()),
                minutes_fallback_model: Some("deepseek-chat".to_string()),
                minutes_fallback_api_key: Some("deepseek-secret".to_string()),
                caption_stt_provider: woom_ai::CaptionSttProvider::Qwen,
                realtime_asr_model: "fun-asr-realtime".to_string(),
                realtime_asr_ws_url: None,
                caption_stt_fallback_ws_url: None,
                caption_correction_model: "qwen3-asr-flash".to_string(),
                corrector_url: None,
                ..woom_ai::Config::default()
            },
            ai_url: None,
            ai_token: None,
            admin_user: None,
            admin_password: None,
            oidc: None,
            events_cable: false,
            database_url: "postgresql://localhost/woom-test".into(),
            usage_database: ":memory:".into(),
        };
        AppState::new(Arc::new(Store::memory()), events::new_bus(), cfg)
    }
}
