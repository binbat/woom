# woom-ai

`woom-ai` is the single model/provider boundary for WOOM. API and meeting
workers use its authenticated HTTP/WebSocket API; caption workers send complete
realtime ASR audio streams to it. Provider credentials are not needed by those
services.

The service owns model selection, provider routing, usage, hotwords, correction
audio buffering and fallback. It also handles offline transcription, text
completion and translation.

## Run

Use the shared `woom.toml` described in the repository README:

```bash
cp conf/woom.toml woom.toml
export WOOM__AI__TOKEN="$(openssl rand -hex 32)"
export WOOM__AI__QWEN_API_KEY="your-provider-key"
cargo run --bin woom-ai -- --config woom.toml
```

`database.url` and `ai.token` are required. The service listens on
`127.0.0.1:6005` by default. Set `ai.listen = "0.0.0.0:6005"` for containers and
set `ai.url` on clients to an address they can reach. Hotwords and the durable
usage journal use the shared PostgreSQL database.

## HTTP and WebSocket API

All routes except `/health` require `Authorization: Bearer <ai.token>`.

| Endpoint | Purpose |
| --- | --- |
| `GET /health` | Process health |
| `GET /v1/capabilities` | Enabled features and safe model catalog |
| `GET /v1/asr` | Realtime Ogg/Opus ASR WebSocket |
| `POST /v1/audio/transcriptions` | Offline audio transcription |
| `POST /v1/audio/corrections` | Second-pass utterance correction |
| `POST /v1/text/completions` | Text generation |
| `POST /v1/translations` | Translate text |
| `POST /v1/asr/keywords` | Create/update a meeting hotword table |
| `POST /v1/asr/keywords/prune` | Remove ended meeting hotword tables |
| `GET /v1/usage` | Cumulative, cursor-paginated usage records |

Realtime audio is Ogg/Opus at 48 kHz mono. Model selection uses WOOM's
selection/version headers and server-derived usage context. Running sessions
keep their captured configuration.

## Provider configuration

Provider fields live under `[ai]` in `woom.toml`. Every field also has a
`WOOM__AI__...` environment override.

```toml
[ai]
qwen_api_key = "your-key"
# Empty qwen_url with a key selects DashScope compatible mode.
qwen_url = ""
minutes_model = "qwen-plus"
translation_model = "qwen-plus"
realtime_asr_model = "fun-asr-realtime"
realtime_asr_ws_url = ""
asr_model = "qwen3-asr-flash"
caption_correction_model = "qwen3-asr-flash"

deepseek_api_key = "your-fallback-key"
deepseek_url = "https://api.deepseek.com/v1"
minutes_fallback_model = "deepseek-chat"
```

For native Ollama text generation, set both:

```toml
[ai]
ollama_url = "http://localhost:11434/v1"
ollama_model = "qwen3"
```

`minutes_url`, `minutes_model`, `minutes_api_key` and their fallback variants
provide an OpenAI-compatible override for meeting text only. They do not change
speech or translation provider selection.

## Local speech runtimes

Build `woom-ai` with `local-speech` to enable native sherpa-onnx runtimes:

```bash
cargo build --release --locked --bin woom-ai --features local-speech
target/release/woom-ai --config woom.toml streaming
target/release/woom-ai --config woom.toml corrector
```

Configure models and trusted local listeners in TOML:

```toml
[ai]
caption_stt_provider = "sherpa"
caption_stt_fallback_ws_url = "ws://127.0.0.1:6006"
corrector_url = "http://127.0.0.1:6007"

[ai.streaming]
listen = "127.0.0.1:6006"
model_dir = "/path/to/streaming-zipformer"
num_threads = 2
max_connections = 8

[ai.correction]
listen = "127.0.0.1:6007"
model_dir = "/path/to/paraformer-zh"
num_threads = 1
max_concurrent = 1
```

Streaming model component paths (`tokens`, `encoder`, `decoder`, `joiner`),
correction `model_path`/`tokens_path`, endpoint timings and thread counts are
also configurable. Local ports are trusted-network interfaces; only `woom-ai`
should access them. Native services need neither Python nor FFmpeg.

Docker targets `runtime`, `stt` and `paraformer` are available:

```bash
docker build --target runtime -t woom-ai -f woom-ai/Dockerfile .
docker build --target stt -t woom-stt -f woom-ai/Dockerfile .
docker build --target paraformer -t woom-paraformer -f woom-ai/Dockerfile .
```

## Quality checks

From the repository root:

```bash
cargo test -p woom-ai --all-targets
cargo test -p woom-ai --no-default-features --all-targets
```

Real-model tests remain opt-in and require model files plus real speech
fixtures. Multi-instance tests use `WOOM_TEST_DATABASE_URL`.
