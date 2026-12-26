# woom-ai

The independent gateway owns streaming ASR, final-caption correction, translation,
background transcription and meeting text providers. WOOM retains meeting
permissions, caption persistence and task scheduling; `woom-media` handles media
subscription, VAD and caption transport. Cloud credentials belong in this service.

Run `woom-ai serve` (the default mode) on port 6005 with `WOOM_AI_TOKEN`
(at least 32 bytes). Set `WOOM_AI_URL=http://127.0.0.1:6005` and the same
`WOOM_AI_TOKEN` on WOOM. Without that URL, WOOM uses the same provider library
in process for compatibility, without native speech dependencies.

Qwen settings (`QWEN_*`), DeepSeek fallback (`DEEPSEEK_API_KEY`,
`MINUTES_FALLBACK_*`) and existing `MINUTES_*` overrides are supported.
`MINUTES_*` configures meeting text only; speech uses `QWEN_API_BASE_URL` /
`QWEN_API_KEY` and `DEEPSEEK_API_BASE_URL` / `DEEPSEEK_API_KEY` independently.
Translation uses `QWEN_TRANSLATION_MODEL` (default `qwen-plus`) and falls back to
`deepseek-chat`.
For local text generation, set `OLLAMA_URL=http://127.0.0.1:11434` and
`OLLAMA_MODEL` together. It uses Ollama's native `/api/chat` endpoint;
configured cloud text providers remain fallbacks.

## Gateway API

All `/v1/*` routes require the AI bearer token. `GET /health` is public.

| Route | Request |
| --- | --- |
| `GET /v1/asr` | WebSocket: start, binary Ogg/Opus frames, stop |
| `POST /v1/audio/corrections` | Multipart `file` (Ogg/Opus), optional `context`; up to 30 seconds |
| `POST /v1/audio/transcriptions` | Multipart `file` (Ogg/Opus), optional `context`; up to 120 seconds |
| `POST /v1/asr/keywords` | JSON `meetingId`, `keywords`; register/update/delete a meeting's hotword table |
| `POST /v1/asr/keywords/prune` | JSON array of active meeting IDs; delete other registered tables |
| `POST /v1/text/completions` | JSON `system`, `user` |
| `POST /v1/translations` | JSON `text`, `language` |
| `GET /v1/capabilities` | Configured capabilities and safe per-stage `models` catalog |

HTTP generation endpoints return `{"text":"..."}`. Audio is limited to 8 MiB.
The gateway protocol is WOOM's own API; provider adapters handle DashScope and
other upstream protocols. It does not expose a DashScope-compatible server API.

Streaming events include `ready`, `partial`, `final`, `revised`, `done`, `error`.
Partials and finals carry a stable `segmentId` and `startMs`, the sentence's
offset within the task audio. Revisions retain both fields. The media worker
combines that offset with the queued audio's capture time and submits
`startedAtMs` to WOOM, so parallel tasks archive in speech order.
A final with
`deferTranslation: true` is followed by `revised` with the same ID, including
when correction fails or returns unchanged text. WOOM then translates the
completed revision. Corrections are bounded and drained before `done`.
The gateway retains original Opus packets and remuxes sentence audio without
decoding. Configure `CAPTION_CORRECTOR_URL` (default localhost:6007), `off`
to disable, or `qwen` for hosted correction; `CAPTION_CORRECTOR_FALLBACK_URL`
selects an optional second service. Correction runs only after finalization. Its total deadline is 8 seconds,
including at most 1 second waiting for capacity and 3 seconds per provider
attempt, leaving time for the fallback when the primary stalls.

## Meeting model selection

WOOM exposes the configured catalog at authenticated `GET /ai/models`
(and `/api/admin/ai/models` for admins). The create-meeting options and in-call
Settings → AI select live ASR, correction and translation. Only the active
meeting owner can update them. Recording transcription, minutes and cleanup
select their model from the meeting record before generation.

The `models` catalog in `/v1/capabilities` contains IDs and display labels only,
never endpoint URLs or credentials. IDs resolve to the operator's current
configuration:

| Stage | IDs |
| --- | --- |
| `realtimeAsr` | `qwen`, `local` |
| `correction` | `off`, `qwen`, `local` |
| `translation` | `qwen`, `deepseek` |
| `transcription` | `qwen`, `deepseek` |
| `minutes`, `cleanup` | `primary`, `secondary`, `ollama` |

Only configured entries appear. Empty IDs preserve the server default and its
fallbacks; explicit selections use only that configured model. To offer local
correction while keeping it off by default, set `CAPTION_CORRECTOR_URL=off` and
`CAPTION_CORRECTOR_FALLBACK_URL=http://127.0.0.1:6007`.
Configuring an endpoint does not health-check its model; an unavailable explicit
model fails the task (live correction keeps the original caption).

The authenticated gateway accepts `x-woom-ai-selection` (a JSON object using
the stage names above) and `x-woom-ai-config-version` (an unsigned integer)
on HTTP, multipart and WS requests. It validates IDs again before opening any
provider request. Bundled mode uses the same resolver. An ASR socket captures
its selection at utterance start, including final correction; new sockets use
the latest meeting selection. Existing jobs finish without restarting media.
Translation captures the selected model when its task is dispatched; selecting
a translation model does not enable anyone's auto-translation preference.

WOOM persists each meeting's selection, version and change history and archives
them in the meeting record. The owner's `PATCH /room/{id}/ai` takes
`meetingNo`, `version` (the expected current version) and `ai`; stale versions
return 409 and stale meeting IDs return 404. Changes publish a room snapshot.
Post-meeting generation endpoints accept optional `?model=<catalog-id>`;
supplying it regenerates that artifact, even when cached. Existing cached
artifacts remain readable without the AI service.

## Native speech modes

`woom-ai` is the Rust adapter for WOOM's CPU-only sherpa-onnx models.
It replaces the Python streaming and Paraformer services. The official
`sherpa-onnx` 2.0.3 Rust bindings call the native inference engine; model weights
and the WOOM wire protocols are unchanged.

- `streaming`: Zipformer transducer or streaming Paraformer, WebSocket on 6006.
- `corrector`: offline Paraformer, `POST /transcribe` on 6007.
- Both modes expose `GET /health` once the model is loaded.

Opus is decoded directly to 16 kHz mono using statically built libopus.
Ogg checksums, sequence numbers, headers, pre-skip and packet continuations
are validated; FFmpeg, PyAV and Python are not needed. Inference runs outside
the async IO threads. Limits reject excess work with HTTP 503 instead of
building an unbounded inference queue.
The decoder differs from the previous PyAV resampling path, so recognition
text and endpoint boundaries may differ even with the same model weights.

## Run locally

From the repository root, with Rust, a C/C++ toolchain and CMake installed:

```sh
cargo build --release --locked --manifest-path woom-ai/Cargo.toml
SHERPA_MODEL_DIR=/path/to/streaming-zipformer \
  woom-ai/target/release/woom-ai streaming
PARAFORMER_MODEL_DIR=/path/to/paraformer-zh \
  woom-ai/target/release/woom-ai corrector
```

Run each mode in its own process. The binding downloads its version-matched
native static libraries at build time. For offline builds, configure
`SHERPA_ONNX_LIB_DIR` or `SHERPA_ONNX_ARCHIVE_DIR` as documented by
[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/tree/master/sherpa-onnx/rust).
The AI gateway uses `CAPTION_STT_FALLBACK_WS_URL=ws://127.0.0.1:6006`.
Set `CAPTION_STT_PROVIDER=sherpa` on the AI gateway to use local ASR directly, including
when Qwen credentials remain configured for translation and meeting artifacts.
The default `qwen` selection uses the local service only as fallback.
The AI gateway uses `CAPTION_CORRECTOR_URL=http://127.0.0.1:6007` when correction
is enabled; `off` disables it. These services do not need cloud API keys.
Their interfaces are intended for trusted local/container networking.

## Configuration

Existing Python service environment variables remain supported:

| Variable | Default | Meaning |
| --- | --- | --- |
| `STT_WS_HOST` / `STT_WS_PORT` | `127.0.0.1` / `6006` | Streaming listen address. |
| `SHERPA_MODEL_DIR` | `./sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20` | Streaming model directory. |
| `SHERPA_ENCODER` / `SHERPA_DECODER` / `SHERPA_JOINER` | Directory scan | Transducer component overrides. |
| `SHERPA_TOKENS` | Model directory `tokens.txt` | Streaming token file. |
| `SHERPA_INT8` | `1` | Prefer int8; `0` prefers fp32. |
| `SHERPA_NUM_THREADS` | `2` | Streaming inference threads. |
| `SHERPA_RULE1_MIN_TRAILING_SILENCE` | `0.8` | Endpoint rule 1, seconds. |
| `SHERPA_RULE2_MIN_TRAILING_SILENCE` | `0.25` | Endpoint rule 2, seconds. |
| `SHERPA_RULE3_MIN_UTTERANCE_LENGTH` | `20` | Forced endpoint duration, seconds. |
| `SHERPA_MAX_CONNECTIONS` | `8` | Maximum concurrent streaming connections. |
| `PARAFORMER_HOST` / `PARAFORMER_PORT` | `127.0.0.1` / `6007` | Correction listen address. |
| `PARAFORMER_MODEL_DIR` | `/opt/sherpa-onnx-paraformer-zh-2024-03-09` | Offline model directory (full Paraformer-zh, int8). |
| `PARAFORMER_MODEL_PATH` | Model directory `model.int8.onnx` | Offline model override. |
| `PARAFORMER_TOKENS_PATH` | Model directory `tokens.txt` | Offline token file. |
| `PARAFORMER_NUM_THREADS` | `1` | Offline inference threads. |
| `PARAFORMER_MAX_CONCURRENT` | `1` | Maximum concurrent correction jobs. |
| `RUST_LOG` | `woom_ai=info` | Log filter; audio and transcripts are not logged. |

The streaming engine is selected from encoder/decoder/joiner file names,
just as in the old service. Offline Paraformer packages cannot be used for
streaming.

The default correction model is the full offline Paraformer-zh checkpoint
(`sherpa-onnx-paraformer-zh-2024-03-09`), with about 217 MiB of int8 weights.
It re-recognizes the original utterance audio once streaming recognition
finalizes. Correction runs once per finalized segment. The model accepts Chinese and English; it does
not use the supplied text context to correct terminology or add punctuation.
The smaller checkpoint remains usable through `PARAFORMER_MODEL_DIR`.

For FunASR's streaming Paraformer ONNX package, use endpoint thresholds
`SHERPA_RULE1_MIN_TRAILING_SILENCE=2.4` and
`SHERPA_RULE2_MIN_TRAILING_SILENCE=1.2`. The shorter Zipformer defaults can
reset Paraformer too often and omit words. Preserve the worker's VAD silence
tail (800 ms by default) so the model can consume its lookahead before `stop`.

## Protocols

Streaming clients send `start` with `sampleRate: 48000`, `channels: 1`,
`format: "ogg/opus"`, then binary chunks of one continuous Ogg stream and
`stop`. Responses are `ready`, `partial`, `final`, `done`, or `error`.
`done` follows all final results. A connection can start another task after
`done`; unfinished/corrupt audio returns an error and closes that connection.

Correction bodies contain a little-endian u32 context byte length, UTF-8
context (up to 4096 bytes), then a complete Ogg/Opus file (up to 30 seconds
and 8 MiB). The response is `{"text":"..."}`. Context is accepted for
compatibility; the Paraformer model does not perform contextual decoding.

## Docker

The two model images share one Rust runtime. From the repository root:

```sh
docker build --target stt -t woom-stt -f woom-ai/Dockerfile .
docker build --target paraformer -t woom-paraformer -f woom-ai/Dockerfile .
```

Both images include their int8 model. The `captions` compose profile builds
these targets automatically. `MODEL_URL` and `MODEL_DIR` build arguments
can select a different matching model package. The `runtime` target contains
only the binary, allowing model directories to be mounted separately.
Linux images use glibc and system C++/OpenMP libraries with statically linked
sherpa-onnx, ONNX Runtime and Opus; there is no Python installation.

## Checks

```sh
cd woom-ai
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

The default tests use synthetic audio and fake recognition backends to check
actual HTTP/WS transports, fragmented stereo Opus, final flushing, repeated
tasks, malformed input, duration/size limits and overload handling. They need
no model weights. Opt-in tests load the real models and require a short
Ogg/Opus speech sample:

```sh
SHERPA_MODEL_DIR=/path/to/zipformer \
PARAFORMER_MODEL_DIR=/path/to/paraformer \
SHERPA_TEST_AUDIO=/path/to/speech.ogg \
  cargo test --locked real_ -- --ignored
```

## Meeting terminology

The gateway accepts optional `meetingId` and `keywords` in the ASR start frame.
WOOM resolves these from server-owned meeting state, rather than trusting the
media worker to choose terms. Update hotword tables through `/v1/asr/keywords`
before starting tasks: table registration happens outside the audio path.
Only the short cache lookup is performed while opening the Qwen WebSocket.
Each meeting has its own table; new tasks use its `vocabulary_id`, and hosted
Qwen correction/transcription also receive the terms as text context. Local
Paraformer currently ignores these hints.

Terms are normalized and deduplicated (32 terms, 40 characters per term,
2048 UTF-8 bytes total). The registry holds at most 128 tables and is persisted
atomically to `WOOM_AI_VOCABULARY_FILE` (standalone default
`./data/asr-vocabularies.json`; compose mounts `/data`). WOOM resynchronizes
keywords and prunes ended meetings every 30 seconds. Use a dedicated gateway
and registry per WOOM deployment; pruning assumes its supplied active list is
complete. Table persistence requires writable, persistent storage.
