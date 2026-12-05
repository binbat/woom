# woom-caption

A standalone caption bot for [WOOM](https://github.com/binbat/woom) meetings.
For every participant currently publishing audio in any WOOM room, it:

1. subscribes to their WebRTC audio stream directly from
   [Live777](https://github.com/binbat/live777) via WHEP,
2. detects speech locally with Earshot on a 16 kHz mono decoded side copy,
   keeping the original Opus packets for Ogg framing without re-encoding,
3. opens an ASR task only for speech and streams Ogg/Opus over an authenticated WebSocket to WOOM, which calls Qwen Fun-ASR-Realtime and falls back to sherpa-onnx Zipformer,
4. receives partial/final transcripts,
5. posts caption segments back to WOOM, which broadcasts them to browsers
   over SSE.

By default, the bot keeps Opus packets for each recognized utterance and asynchronously
re-recognizes it with the small, CPU-only Paraformer model after the stream
finalizes the sentence. Live partials and the immediate final remain
visible, and Paraformer then revises the same caption segment. Optional
provisional prefix revisions can be enabled with a non-zero interval, but they
may rewrite unstable text while someone is speaking.
A local Qwen3-ASR adapter remains available for deployments that want to run correction on their own hardware. Cloud Qwen and DeepSeek requests are made by the WOOM Rust service; cloud API keys do not belong in the bot container.

The Zipformer streaming recognizer and default Paraformer correction model run
on CPU. Paraformer uses an int8 model of about 78 MB and one inference thread.
It is an offline recognizer, not a streaming model.

```
                        publish (WHIP)
   browser Alice ─────────────────────────┐
                                          ▼
   browser Bob ──────────────►  Live777 ──WHEP──► woom-caption ──WS──► WOOM AI gateway
        ▲                          (media :7777)      │               (Qwen / sherpa)
        │                                             │ POST /room/{id}/caption
        └──────────── SSE captions ◄── WOOM ◄─────────┘
                                     (http :4000)
```

The bot learns whom to subscribe to by polling WOOM: `GET /caption/streams`
returns the rooms with ongoing meetings and their audio-publishing
participants, whose `userId` is the Live777 stream id. The caption polling, audio gateway, correction and posting routes are guarded by the WOOM server's `CAPTION_TOKEN` bearer token.

The bot connects to WOOM at `/caption/asr` using the caption bearer token. WOOM routes streaming audio through Qwen Fun-ASR-Realtime, falling back to the configured sherpa-onnx Zipformer WebSocket. Finalized captions are translated by WOOM only when a participant has enabled automatic translation; Qwen is primary and DeepSeek is optional fallback. Translation text is attached to the same caption segment.

## Configuration

| Environment variable       | Default                 | Description |
|----------------------------|-------------------------|-------------|
| `CAPTION_TOKEN`            | *(required)*            | Bearer token for WOOM's caption endpoints; must match the server's `CAPTION_TOKEN`. Must be at least 16 bytes. |
| `WOOM_URL`                 | `http://localhost:4000` | WOOM base URL. |
| `LIVE777_URL`              | `http://localhost:7777` | Live777 base URL (WHEP). |
| `LIVE777_TOKEN`            | *(none)*                | Optional static bearer token for Live777. |
| `POLL_INTERVAL_SECS`       | `3`                     | How often to poll `GET /caption/streams`. |
| `CAPTION_VAD_ENABLED` | `true` | Suppress idle audio and open ASR tasks only for speech. Set to `false` for continuous streaming. |
| `CAPTION_VAD_PRE_ROLL_MS` | `300` | Audio retained before detected speech, plus the onset confirmation window (80–1000 ms). |
| `CAPTION_VAD_MIN_SPEECH_MS` | `64` | Consecutive detected speech needed to open a task; filters short noises (16–300 ms). |
| `CAPTION_VAD_SILENCE_MS` | `800` | Trailing silence sent before finishing the task; also closes tasks on RTP/DTX gaps (200–5000 ms). |
| `CAPTION_MIN_INTERVAL_MS`  | `300`                   | Minimum interval between partial-caption posts per speaker (finals are posted immediately). |
| `CAPTION_CORRECTOR_URL`    | `http://127.0.0.1:6007` | Primary correction service (local Paraformer by default). Set to `off` to disable correction. |
| `CAPTION_CORRECTOR_FALLBACK_URL` | WOOM `/caption/ai/correct` | Optional secondary correction service; WOOM uses its configured Qwen provider. |
| `CAPTION_CORRECTION_INTERVAL_MS` | `0` | Interval for provisional prefix revisions. Default `0` runs correction only after Zipformer finalizes; set e.g. `1000` to experiment with live revisions. Keep at `0` for cloud Qwen to avoid repeated API calls. |
| `SHERPA_RULE1_MIN_TRAILING_SILENCE` | `0.8` seconds | Silence needed to finalize after a decoded sentence (reference STT server). |
| `SHERPA_RULE2_MIN_TRAILING_SILENCE` | `0.25` seconds | Silence needed to finalize at a mid-sentence pause. Lower values split more aggressively and may cut phrases short. |

VAD runs per speaker with a small embedded Earshot detector; no model download or
GPU is required. It preserves the sentence onset, sends trailing silence for
provider endpointing, then explicitly finishes the ASR task and waits for its
final result. No cloud task is created while the microphone is idle. Audio
arriving during connection setup or final flushing is buffered (up to 10 seconds
per speaker); provider outages beyond that limit drop buffered audio with a
warning. Brief pauses below the silence threshold keep the same task. Decode
failures fail open rather than silently removing voice. Only submitted audio is
retained for optional caption correction. VAD can miss very quiet speech or
mistake background noise for speech; adjust the timings or disable it when
comparing recognition quality. Submitted pre-roll/tail audio is still billable.

Live translation is off until a participant enables automatic caption
translation in their settings. WOOM reads the unique target languages currently requested in the meeting and generates translations when final captions arrive. If nobody has enabled translation, WOOM makes no translation API requests.

Logs go to stderr via `tracing`; set `RUST_LOG` (e.g. `RUST_LOG=woom_caption=debug`)
for more detail. Tokens are never logged.

## Quickstart

Prerequisites: a running WOOM server with `CAPTION_TOKEN` set, a running
Live777, a Rust toolchain and CMake. The bot statically builds its vendored
Opus decoder for local VAD; no system libopus or ffmpeg installation is required.
Local model adapters use PyAV to decode/resample Ogg/Opus to 16 kHz mono
inside their containers; PyAV wheels include the required media libraries.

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

WOOM connects to the configured sherpa WebSocket fallback using `CAPTION_STT_FALLBACK_WS_URL`; set it on the WOOM process, for example `ws://127.0.0.1:6006`. The caption bot always sends its stream to WOOM.

### Optional Qwen correction backends

Paraformer remains the default local correction model. To use a local Qwen3-ASR
model instead, install `mlx-audio==0.3.1` and `av>=14,<17`, start the adapter, and point the
bot's `CAPTION_CORRECTOR_URL` at it:

```bash
QWEN_MODEL_PATH=/path/to/Qwen3-ASR-1.7B-4bit \
  python3 scripts/qwen_corrector_server.py
CAPTION_CORRECTOR_URL=http://127.0.0.1:6008 cargo run
```

To use hosted Qwen correction, set `CAPTION_CORRECTOR_URL` to WOOM's
`/caption/ai/correct` endpoint and configure `QWEN_API_KEY` in the WOOM process.
Keep Paraformer as the fallback with `CAPTION_CORRECTOR_FALLBACK_URL` if desired.
The cloud endpoint sends the finalized segment audio to the configured provider.

## Docker

The bot image is a small alpine multi-stage build (`caption-bot/Dockerfile`),
built from the repository root so it includes the shared `crates/woom-audio`
framing library: `docker build -f caption-bot/Dockerfile .`.
The sherpa fallback image (`caption-bot/scripts/Dockerfile`) includes the bilingual
Zipformer model; the Paraformer correction image
(`caption-bot/scripts/corrector.Dockerfile`) includes the int8 Mandarin model.

From the repository root, the `captions` compose profile builds and runs
both, expecting the WOOM server on the host (development) and Live777 from
the same compose project. Configure Qwen credentials on WOOM, not in the bot:

```bash
export CAPTION_TOKEN="<same value as the WOOM server's CAPTION_TOKEN>"
docker compose --profile captions up -d --build
```

For a split deployment point `WOOM_URL` and `LIVE777_URL` at the right hosts; configure `CAPTION_STT_FALLBACK_WS_URL` on WOOM if you use sherpa fallback.

## STT WebSocket protocol

One WebSocket connection per speech burst when VAD is enabled; otherwise one
continuous connection per speaker.

Client (this bot) → server:

- text `{"type":"start","sampleRate":48000,"channels":1,"format":"ogg/opus","language":"auto"}`
- binary frames containing one continuous Ogg/Opus stream, ~100 ms per frame;
  headers appear once after each start, page sequence/granules continue across
  frames, and the final real packet is marked EOS before stop
- text `{"type":"stop"}` on shutdown

Server → client (JSON text frames):

- `{"type":"ready"}` — session set up, audio may be sent
- `{"type":"done"}` — all final results have been flushed after stop; close the task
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

## Audio format

All audio interfaces use Ogg/Opus. The streaming gateway forwards the same Ogg
bytes to Fun-ASR (`format=opus`, 48 kHz) or the sherpa adapter. Headers request
mono output using Opus mapping family 0; the receiver can downmix stereo Opus
packets without the sender decoding or re-encoding them.

Correction requests retain their binary envelope: little-endian u32 UTF-8
context length, context bytes (at most 4096), then a complete Ogg/Opus file
(up to 30 seconds, 8 MiB). Each utterance includes its own headers and EOS.
An 80 ms preroll at utterance cuts is marked as pre-skip. Local Paraformer
and optional local Qwen decode with `scripts/ogg_audio.py`; hosted Qwen
receives `data:audio/ogg;base64,...`. Old PCM clients/adapters must be updated
together with the server. `QWEN_REALTIME_FORMAT` is no longer used.

Run adapter regression tests with:

```bash
python -m unittest discover -s caption-bot/scripts -p 'test_*.py'
```
