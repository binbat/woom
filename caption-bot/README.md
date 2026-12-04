# woom-caption

A standalone caption bot for [WOOM](https://github.com/binbat/woom) meetings.
For every participant currently publishing audio in any WOOM room, it:

1. subscribes to their WebRTC audio stream directly from
   [Live777](https://github.com/binbat/live777) via WHEP,
2. decodes Opus to 16 kHz mono PCM,
3. streams the PCM over a WebSocket to an external streaming-STT server,
4. receives partial/final transcripts,
5. posts caption segments back to WOOM, which broadcasts them to browsers
   over SSE.

By default, the bot keeps PCM for each Zipformer utterance and asynchronously
re-recognizes it with the small, CPU-only Paraformer model after Zipformer
finalizes the sentence. Zipformer's live partials and immediate final remain
visible, and Paraformer then revises the same caption segment. Optional
provisional prefix revisions can be enabled with a non-zero interval, but they
may rewrite unstable text while someone is speaking.
An optional Qwen adapter can replace Paraformer for local Qwen deployments or
the Alibaba Cloud Model Studio API.

The Zipformer streaming recognizer and default Paraformer correction model run
on CPU. Paraformer uses an int8 model of about 78 MB and one inference thread.
It is an offline recognizer, not a streaming model.

```
                        publish (WHIP)
   browser Alice ─────────────────────────┐
                                          ▼
   browser Bob ──────────────►  Live777 ──WHEP──► woom-caption ──WS──► STT server
        ▲                          (media :7777)      │               (sherpa-onnx)
        │                                             │ POST /room/{id}/caption
        └──────────── SSE captions ◄── WOOM ◄─────────┘
                                     (http :4000)
```

The bot learns whom to subscribe to by polling WOOM: `GET /caption/streams`
returns the rooms with ongoing meetings and their audio-publishing
participants, whose `userId` is the Live777 stream id. Both caption endpoints
are guarded by the WOOM server's `CAPTION_TOKEN` bearer token.

The captions compose profile routes streaming recognition through Qwen
Fun-ASR-Realtime when `QWEN_API_KEY` is configured. If Qwen cannot start a
session, the gateway falls back to the local sherpa-onnx Zipformer. Finalized
captions can also be translated asynchronously through the Qwen text API, with
DeepSeek as an optional fallback; the translation is attached to the same
segment and appears below the source text.

## Configuration

| Environment variable       | Default                 | Description |
|----------------------------|-------------------------|-------------|
| `CAPTION_TOKEN`            | *(required)*            | Bearer token for WOOM's caption endpoints; must match the server's `CAPTION_TOKEN`. Must be at least 16 bytes. |
| `WOOM_URL`                 | `http://localhost:4000` | WOOM base URL. |
| `LIVE777_URL`              | `http://localhost:7777` | Live777 base URL (WHEP). |
| `LIVE777_TOKEN`            | *(none)*                | Optional static bearer token for Live777. |
| `STT_WS_URL`               | `ws://127.0.0.1:6006`   | Streaming-STT WebSocket URL (see protocol below). |
| `POLL_INTERVAL_SECS`       | `3`                     | How often to poll `GET /caption/streams`. |
| `CAPTION_MIN_INTERVAL_MS`  | `300`                   | Minimum interval between partial-caption posts per speaker (finals are posted immediately). |
| `CAPTION_CORRECTOR_URL`    | Qwen adapter when `QWEN_API_KEY` is set, otherwise `http://127.0.0.1:6007` | Primary correction service. Set to `off` to disable the second pass. |
| `CAPTION_CORRECTOR_FALLBACK_URL` | `http://127.0.0.1:6007` when Qwen is primary | Secondary correction service. The captions compose profile uses local sherpa-onnx Paraformer here. |
| `QWEN_TEXT_MODEL` | `qwen-plus` | Model used for live caption translation. |
| `CAPTION_TRANSLATION_FALLBACK_URL` | `https://api.deepseek.com/v1` | Secondary OpenAI-compatible translation provider. Enabled when `DEEPSEEK_API_KEY` is set. |
| `CAPTION_TRANSLATION_FALLBACK_MODEL` | `deepseek-chat` | Secondary model for live caption translation. |
| `CAPTION_CORRECTION_INTERVAL_MS` | `0` | Interval for provisional prefix revisions. Default `0` runs correction only after Zipformer finalizes; set e.g. `1000` to experiment with live revisions. Keep at `0` for cloud Qwen to avoid repeated API calls. |
| `QWEN_CORRECTOR_URL`       | *(legacy alias)*        | Older name for `CAPTION_CORRECTOR_URL`. |
| `SHERPA_RULE1_MIN_TRAILING_SILENCE` | `0.8` seconds | Silence needed to finalize after a decoded sentence (reference STT server). |
| `SHERPA_RULE2_MIN_TRAILING_SILENCE` | `0.25` seconds | Silence needed to finalize at a mid-sentence pause. Lower values split more aggressively and may cut phrases short. |

Live translation is off until a participant enables automatic caption
translation in their settings. WOOM reports the unique target languages
currently requested in each meeting; the bot translates each finalized
caption once per requested language. If nobody has enabled translation, the
bot makes no translation API requests.

Logs go to stderr via `tracing`; set `RUST_LOG` (e.g. `RUST_LOG=woom_caption=debug`)
for more detail. Tokens are never logged.

## Quickstart

Prerequisites: a running WOOM server with `CAPTION_TOKEN` set, a running
Live777, and a C toolchain with `cmake` (the Opus dependency is vendored
and built from source — no system libopus needed).

```bash
# 1. Reference streaming STT server (sherpa-onnx, bilingual Zipformer, int8 ~190 MB)
pip install -r scripts/requirements.txt
wget https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20.tar.bz2
tar xf sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20.tar.bz2
python3 scripts/sherpa_ws_server.py    # listens on ws://127.0.0.1:6006

# 2. Default offline Paraformer correction service (CPU, int8 ~78 MB)
wget https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-paraformer-zh-small-2024-03-09.tar.bz2
tar xf sherpa-onnx-paraformer-zh-small-2024-03-09.tar.bz2
PARAFORMER_MODEL_DIR=./sherpa-onnx-paraformer-zh-small-2024-03-09 \
  python3 scripts/paraformer_corrector_server.py # listens on 127.0.0.1:6007

# 3. The bot (Paraformer correction is enabled by default)
export CAPTION_TOKEN="<same value as the WOOM server's CAPTION_TOKEN>"
cargo run --release

# 3. Start a WOOM meeting in a browser, unmute, and speak — captions appear
#    for all participants in the room.
```

Any STT server implementing the protocol below can be used instead of the
reference server; point `STT_WS_URL` at it.

### Optional Qwen correction backends

Qwen is the configured primary in the captions compose profile, with local
sherpa-onnx Paraformer as fallback. Without a Qwen key, the bot defaults to
the local correction service. To use a local Qwen3-ASR model on Apple
Silicon, install `mlx-audio==0.3.1`, download a compatible MLX model, and run
the local endpoint on port 6008:

```bash
QWEN_MODEL_PATH=/path/to/Qwen3-ASR-1.7B-4bit \
  python3 scripts/qwen_corrector_server.py # listens on 127.0.0.1:6008
CAPTION_CORRECTOR_URL=http://127.0.0.1:6008 cargo run
```

To use Qwen3-ASR-Flash through Alibaba Cloud Model Studio, run the API adapter
with your region-specific Workspace ID and API key:

```bash
export DASHSCOPE_API_KEY="<Model Studio API key>"
export QWEN_API_BASE_URL="https://dashscope.aliyuncs.com/compatible-mode/v1"
python3 scripts/qwen_api_corrector_server.py # listens on 127.0.0.1:6008
CAPTION_CORRECTOR_URL=http://127.0.0.1:6008 CAPTION_CORRECTOR_FALLBACK_URL=http://127.0.0.1:6007 cargo run
```

The adapter sends each finalized segment as a Base64 WAV payload to the
Qwen3-ASR-compatible `chat/completions` API. It can also call a locally hosted
OpenAI-compatible Qwen server by setting `QWEN_API_BASE_URL` to its `/v1` URL
and `QWEN_API_MODEL` to its served model name; no key is needed on loopback.
Set `CAPTION_CORRECTOR_URL=http://127.0.0.1:6007` to switch back to
Paraformer. Zipformer's live partials and immediate final remain available
with either backend. Local MLX Qwen uses recent transcript context; the small
Paraformer model does not support contextual decoding. The cloud option sends
meeting audio to the configured provider and may incur usage charges.

## Docker

The bot image is a small alpine multi-stage build (`caption-bot/Dockerfile`).
The STT image (`caption-bot/scripts/Dockerfile`) includes the bilingual
Zipformer model; the Paraformer correction image
(`caption-bot/scripts/corrector.Dockerfile`) includes the int8 Mandarin model.

From the repository root, the `captions` compose profile builds and runs
both, expecting the WOOM server on the host (development) and Live777 from
the same compose project:

```bash
export CAPTION_TOKEN="<same value as the WOOM server's CAPTION_TOKEN>"
docker compose --profile captions up -d --build
```

For a split deployment point `WOOM_URL` / `LIVE777_URL` / `STT_WS_URL` at
the right hosts instead.

## STT WebSocket protocol

One WebSocket connection per speaker.

Client (this bot) → server:

- text `{"type":"start","sampleRate":16000,"channels":1,"format":"s16le","language":"auto"}`
- binary frames of PCM s16le, 16 kHz, mono, ~100 ms each (3200 bytes)
- text `{"type":"stop"}` on shutdown

Server → client (JSON text frames):

- `{"type":"ready"}` — session set up, audio may be sent
- `{"type":"partial","text":"..."}` — in-progress transcript of the current
  utterance; later partials replace earlier ones
- `{"type":"final","text":"..."}` — committed transcript of a finished
  utterance (endpoint detected, or the stream stopped)
- `{"type":"error","message":"..."}` — recoverable server-side error

Partial transcripts of one utterance are posted to WOOM under a shared segment
id (throttled to at most one post per `CAPTION_MIN_INTERVAL_MS`, latest wins),
so browsers revise the caption line in place; a final is posted immediately
and commits the segment. The configured correction model may post a revised
final under the same segment id; the next utterance gets a fresh id.

`scripts/sherpa_ws_server.py` is the reference implementation of the server
side; its model, listen address, and thread count are configurable via
environment variables (see the header comment in the script).

## Swapping models / engines

The reference server auto-detects the sherpa-onnx engine from the model
directory contents — the bot and the WS protocol stay untouched either way:

- `encoder` + `decoder` + `joiner` ONNX files → transducer, e.g. the default
  bilingual (zh/en) streaming Zipformer
- `encoder` + `decoder` ONNX files, no joiner → streaming Paraformer, e.g.
  `sherpa-onnx-streaming-paraformer-bilingual-zh-en`
- anything else (including offline Paraformer packages with a single
  `model.onnx`, which are not streaming models) → startup fails with a clear
  message

Point `SHERPA_MODEL_DIR` at the model you want; int8 files are preferred when
both precisions are present (`SHERPA_INT8=0` to prefer fp32):

```bash
wget https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-paraformer-bilingual-zh-en.tar.bz2
tar xf sherpa-onnx-streaming-paraformer-bilingual-zh-en.tar.bz2
SHERPA_MODEL_DIR=./sherpa-onnx-streaming-paraformer-bilingual-zh-en \
  python3 scripts/sherpa_ws_server.py
```

The STT Docker image bakes the model in at build time; swap it with the
`MODEL_URL` / `MODEL_DIR` build ARGs:

```bash
docker build -t woom-stt:paraformer \
  --build-arg MODEL_URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-paraformer-bilingual-zh-en.tar.bz2 \
  --build-arg MODEL_DIR=sherpa-onnx-streaming-paraformer-bilingual-zh-en \
  scripts/
```

Which engine when? Keep the default **bilingual Zipformer** for mixed
Chinese/English rooms — on code-switched speech ("加了 ES 是一般现在时") it is
measurably better. Pick a **Paraformer** build for Mandarin-heavy rooms: the
paraformer-zh family is trained Mandarin-first (and handles dialects such as
Sichuanese/Henanese), trading some English accuracy for it. The strictly
Chinese-only `sherpa-onnx-paraformer-zh-*` packages are *offline* models and
cannot replace the streaming websocket recognizer. The separate default
correction service uses the 78 MB int8 offline Mandarin package.

## Development

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Layout: `src/main.rs` (config + supervisor that diffs polled state against
running pipelines), `src/woom.rs` (WOOM caption API client), `src/whep.rs`
(WHEP subscriber on the `webrtc` crate), `src/audio.rs` (Opus decode, mono
downmix, 48→16 kHz resample, 100 ms chunking), `src/stt.rs` (protocol types +
mockable WebSocket client traits), `src/speaker.rs` (per-speaker pipeline:
reconnecting STT, partial throttling, segment ids), `scripts/` (reference STT
server).
