# woom-ai-gateway

The single model/provider boundary for WOOM v2. API, meeting workers and
caption workers never need cloud provider credentials.

The gateway owns model selection, cloud and local provider routing, usage,
hotwords, correction audio buffering and provider fallback. Realtime ASR audio
is fully proxied through the gateway; it is not an authentication-only service.

## Run

```bash
export DATABASE_URL="postgresql://woom:woom@localhost:5432/woom"
export WOOM_AI_GATEWAY_TOKEN="$(openssl rand -hex 32)"
export QWEN_API_KEY="your-provider-key"
cargo run --release --locked
```

The service listens on `127.0.0.1:6005` by default. Set `WOOM_AI_HOST=0.0.0.0`
for container deployments and `WOOM_AI_PORT` to change the port. Configure
`WOOM_AI_GATEWAY_URL` and the same token on WOOM and caption workers.

Hotwords and the durable usage journal are stored in PostgreSQL. Local JSON
vocabulary files and production SQLite usage files are not used.

## HTTP and WebSocket API

All routes except `/health` require `Authorization: Bearer <gateway token>`.

| Endpoint | Purpose |
| --- | --- |
| `GET /health` | Process health |
| `GET /v1/capabilities` | Enabled features and safe model catalog |
| `GET /v1/asr` | Realtime Ogg/Opus ASR WebSocket |
| `POST /v1/audio/transcriptions` | Offline audio transcription, multipart `file` + optional `context` |
| `POST /v1/audio/corrections` | Second-pass utterance correction |
| `POST /v1/text/completions` | Text generation with `system` and `user` |
| `POST /v1/translations` | Translate `text` into `language` |
| `POST /v1/asr/keywords` | Create/update a meeting hotword table |
| `POST /v1/asr/keywords/prune` | Remove ended meeting hotword tables |
| `GET /v1/usage` | Cumulative, cursor-paginated usage records |

Model selection is sent using WOOM's selection/version headers and server-derived
usage context. Explicit configured model IDs select only that model; empty IDs
retain configured defaults/fallbacks. Running realtime sessions keep their
captured configuration.

Realtime audio is Ogg/Opus at 48 kHz mono. The gateway forwards complete audio
to the selected provider, normalizes partial/final events, retains utterance
audio for second-pass correction and releases revised captions with stable
segment IDs.

## Providers

### Qwen

```bash
export QWEN_API_KEY="your-key"
export QWEN_API_BASE_URL="https://dashscope.aliyuncs.com/compatible-mode/v1"
export QWEN_TEXT_MODEL="qwen-plus"
export QWEN_TRANSLATION_MODEL="qwen-plus"
export QWEN_REALTIME_MODEL="fun-asr-realtime"
export POST_MEETING_ASR_MODEL="qwen3-asr-flash"
export CAPTION_CORRECTION_MODEL="qwen3-asr-flash"
```

`QWEN_REALTIME_WS_URL` overrides the realtime WebSocket endpoint when needed.

### DeepSeek fallback

```bash
export DEEPSEEK_API_KEY="your-key"
export DEEPSEEK_API_BASE_URL="https://api.deepseek.com/v1"
export MINUTES_FALLBACK_MODEL="deepseek-chat"
```

### Ollama text

```bash
export OLLAMA_URL="http://localhost:11434/v1"
export OLLAMA_MODEL="qwen3"
```

### Legacy text overrides

`MINUTES_URL`, `MINUTES_MODEL`, `MINUTES_API_KEY` and their fallback variants
override meeting text only. They never change speech or translation provider
selection.

## Local speech runtimes

The default `local-speech` feature provides native sherpa-onnx runtimes:

```bash
SHERPA_MODEL_DIR=/path/to/streaming-zipformer \
  target/release/woom-ai-gateway streaming   # trusted ASR WebSocket on 6006
PARAFORMER_MODEL_DIR=/path/to/paraformer-zh \
  target/release/woom-ai-gateway corrector   # trusted correction HTTP on 6007
```

Point the gateway at them with:

```bash
export CAPTION_STT_PROVIDER=sherpa
export CAPTION_STT_FALLBACK_WS_URL=ws://127.0.0.1:6006
export CAPTION_CORRECTOR_URL=http://127.0.0.1:6007
```

Local ports are trusted-network interfaces; only the AI gateway should access
them. Native services need neither Python nor FFmpeg.

Docker targets `runtime`, `stt` and `paraformer` are available:

```bash
docker build --target runtime -t woom-ai-gateway -f woom-ai-gateway/Dockerfile .
docker build --target stt -t woom-stt -f woom-ai-gateway/Dockerfile .
docker build --target paraformer -t woom-paraformer -f woom-ai-gateway/Dockerfile .
```

## Quality checks

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --no-default-features --all-targets
```

Real-model tests remain opt-in and require model files plus real speech
fixtures. Multi-instance tests use `WOOM_TEST_DATABASE_URL`.
