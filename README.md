<h1 align="center">
  <img src="./webapp/public/logo.svg" alt="WOOM" width="200">
  <br>WOOM<br>
</h1>

<div align="center">
    <a href="https://discord.gg/mtSpDNwCAz"><img src="https://img.shields.io/badge/-Discord-424549?style=social&logo=discord" height=25></a>
    &nbsp;
    <a href="https://t.me/binbatlib"><img src="https://img.shields.io/badge/-Telegram-red?style=social&logo=telegram" height=25></a>
    &nbsp;
    <a href="https://twitter.com/binbatlab"><img src="https://img.shields.io/badge/-Twitter-red?style=social&logo=x" height=25></a>
</div>

---

A self-hosted meeting service built on the [Live777](https://github.com/binbat/live777) WebRTC engine (WHIP/WHEP).

## Requirements

- Node.js 26 and npm
- Stable Rust with rustfmt and Clippy
- Live777/Liveion on port 7777
- Docker for the default Liveion service and container builds

Start Liveion:

```bash
docker compose up -d
```

Docker Compose loads [`conf/live777.toml`](./conf/live777.toml), which restricts
video to H264 and audio to Opus for both WHIP publishing and WHEP subscribing.
CI E2E tests use the same configuration.

The WebApp also prefers H264, then VP9 when publishing, retaining all other
supported codecs as fallbacks, including H265 and AV1.
If using a separately managed Live777 instance, apply the same codec whitelist;
WOOM does not transcode streams from other publishers.

## Development

Generate a secret once and keep it stable across restarts. Existing user tokens and room ownership depend on it.

```bash
export SECRET="$(openssl rand -hex 32)"
npm ci
npm run build
cargo run
```

`cargo run` serves the production WebApp and API on `http://localhost:4000`. The initial `npm run build` creates `static/dist`, which is required when compiling the backend.

For frontend development, run Vite in another terminal:

```bash
npm run dev
```

Vite listens on `http://localhost:5173` and proxies the API, browser logs, WHIP/WHEP and session signaling through the Rust server on port 4000.

The WebApp supports English (default) and Simplified Chinese. Change the language
under **Settings → General → Language**, or use the language selector on `/admin`.
The choice applies immediately and is saved in this browser. Interface labels,
errors and dates follow the selected language; participant names, chat, captions
and generated meeting content retain their original text.

## Meeting layouts

Use the layout selector above the meeting stage (also in **Settings → General**):

- **Auto** uses a grid until someone shares their screen, then gives the shared
  screen the main stage.
- **Grid** keeps every visible stream, including shared screens, in the grid.
- **Speaker** gives one participant the main stage, with a strip on the right on
  desktop or below on mobile. Automatic focus prioritizes shared screens, then
  the designated presenter, then the first remote participant (or yourself).

Pin a tile or choose a participant from the main-participant selector to keep
that person on the main stage, including while someone else shares a screen.
Unpin to return to automatic focus. A pin clears when the person leaves or you
switch layouts; only the layout preference is saved for future meetings.
Speaker view selects a participant rather than following microphone activity.

The main stage reuses the tile's existing media stream and plays no additional
copy of the audio. The nine-participant tile limit still applies; selecting a
hidden participant brings them into that set. Focused video is enabled despite
the default six-video limit, while explicit per-participant video choices are
preserved.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `SECRET` | required | HS512 signing secret; at least 32 bytes, not a known default |
| `PORT` | `4000` | WOOM HTTP port |
| `LIVE777_URL` | `http://localhost:7777` | Upstream Live777/Liveion URL |
| `LIVE777_TOKEN` | empty | Optional upstream bearer token |
| `DATA_FILE` | `./data/woom.json` | Durable state file; `:memory:` disables persistence for tests |
| `LOG_READ_TOKEN` | empty | Optional admin token for reading browser diagnostics; at least 32 bytes when set |
| `CAPTION_TOKEN` | empty | Optional static token enabling the live-captions API used by `woom-media/`; at least 32 bytes when set |
| `WOOM_AI_URL` / `WOOM_AI_TOKEN` | unset | Independent AI gateway URL and bearer token (at least 32 bytes; defaults to CAPTION_TOKEN). Without URL, use the bundled provider library. |
| `EVENTS_CABLE` | empty (disabled) | Optional opt-in (any value except empty/`0`/`false`) dual-push of room events over a Live777 cable datachannel alongside SSE; requires the Live777 cable messages API (merged, no release yet — dev compose and CI build a pinned live777 commit) and a single-node Live777 (cables do not bridge liveman cascade nodes) |
| `QWEN_API_KEY` | empty | Alibaba Cloud Model Studio key. Enables Qwen meeting minutes, transcript cleanup, live streaming ASR, live translation and optional hosted caption correction. |
| `QWEN_API_BASE_URL` | DashScope compatible endpoint when the key is set | OpenAI-compatible API base URL for Qwen text tasks. |
| `QWEN_TEXT_MODEL` | `qwen-plus` | Model for meeting minutes, transcript cleanup and live caption translation. |
| `QWEN_REALTIME_MODEL` | `fun-asr-realtime` | Model for live streaming captions. |
| `QWEN_REALTIME_WS_URL` | DashScope realtime endpoint | Optional WebSocket override for live streaming ASR. |
| `CAPTION_STT_PROVIDER` | `qwen` | Live ASR provider: `qwen` uses cloud realtime with optional local fallback; `sherpa` sends audio directly to the local service while retaining cloud text tasks. |
| `CAPTION_STT_FALLBACK_WS_URL` | empty | Local sherpa-onnx streaming-STT WebSocket; required when `CAPTION_STT_PROVIDER=sherpa`, otherwise used when Qwen realtime is unavailable. |
| `CAPTION_CORRECTION_MODEL` | `qwen3-asr-flash` | Optional hosted Qwen model used by `/caption/ai/correct`; local Paraformer is the AI gateway default. |
| `DEEPSEEK_API_KEY` | empty | Enables DeepSeek fallback for meeting minutes, transcript cleanup and live caption translation when Qwen fails. |
| `MINUTES_FALLBACK_URL` | `https://api.deepseek.com/v1` | OpenAI-compatible fallback base URL. |
| `MINUTES_FALLBACK_MODEL` | `deepseek-chat` | Fallback model name. |
| `MINUTES_FALLBACK_API_KEY` | `DEEPSEEK_API_KEY` | Optional explicit fallback bearer key. |
| `POST_MEETING_ASR_MODEL` | `qwen3-asr-flash` | Qwen audio model for background transcription of archived Live777 recordings. |
| `MINUTES_URL` / `MINUTES_MODEL` / `MINUTES_API_KEY` | empty | Legacy override for the primary minutes/cleanup provider; `MINUTES_MODEL` remains required when `MINUTES_URL` is set. |
| `ADMIN_USER` | empty | Optional admin console username; both `ADMIN_USER` and `ADMIN_PASSWORD` must be set to enable the console |
| `ADMIN_PASSWORD` | empty | Admin console password; at least 16 bytes when set |

Provider settings (`QWEN_*`, `DEEPSEEK_*`, `MINUTES_*`, `POST_MEETING_ASR_MODEL` and ASR/correction selection) belong on `woom-ai` when `WOOM_AI_URL` is set. For native Ollama text generation, set `OLLAMA_URL` and `OLLAMA_MODEL` on the AI gateway. See [woom-ai](./woom-ai/README.md) for its API and model configuration.

WOOM requires membership authorization for room events, chat, presence and media signaling. Room passwords and secrets are never included in API responses or startup logs.

### Browser diagnostics for AI analysis

The browser reports errors, warnings and WebRTC lifecycle events to WOOM. Set a separate admin token to enable the diagnostic export endpoint:

```bash
export LOG_READ_TOKEN="$(openssl rand -hex 32)"
curl -H "Authorization: Bearer $LOG_READ_TOKEN" \
  "http://localhost:4000/log?meetingId=123-456-789&limit=500" \
  -o woom-browser-log.ndjson
```

Filters include `meetingId`, `sessionId`, `level`, `since` (epoch milliseconds) and `limit`. The NDJSON output contains session and meeting identifiers, timestamps, event data, page URL and user agent, so it can be supplied directly to an AI assistant for troubleshooting.

`whip_rtp` and `whep_rtp` report the first active RTP sample per connection,
including negotiated codecs, payload types, packet/byte counters and encoded
or decoded frame counts. `whep_video_unavailable` reports rejected or stalled
video without repeatedly disconnecting working audio. Transport failures and
media stalls without working audio have at most three automatic reconnects,
with 10s and 20s between retries. A warning offers manual reconnect after
exhaustion; retries reset after 30s of healthy media or an explicit reconnect.
These diagnostics contain no SDP or ICE credentials.

`GET /log` is disabled when `LOG_READ_TOKEN` is unset and never accepts an ordinary user JWT. The in-memory buffer retains the most recent 5000 entries and is cleared on restart; long-term history remains available through the existing `client_log` service-log output. Exported data is redacted, but should still be treated as sensitive diagnostic material.

### Live captions

WOOM supports live meeting subtitles through an optional sidecar process, [`woom-media/`](./woom-media/README.md) (binary `woom-media`). For every participant publishing audio, the bot subscribes to their Live777 stream over WHEP, detects speech locally with Earshot on a decoded side copy, frames the original Opus as Ogg without re-encoding, streams speech through WOOM to the independent `woom-ai` gateway (Qwen Fun-ASR with a CPU-only sherpa-onnx fallback), and posts caption segments back to WOOM. VAD is enabled by default: it retains 300 ms of pre-roll, confirms 64 ms of speech and finishes each ASR task after 800 ms of trailing silence, so idle microphones do not continuously upload audio. See the bot README for tuning and disabling VAD. Browsers receive them as `caption` SSE events and render an overlay. Partial segments are ephemeral; final segments are archived into the meeting record and exposed through the records APIs as the meeting transcript.

The local Zipformer and Paraformer adapters are Rust services in
[`woom-ai/`](./woom-ai/README.md), with no Python or FFmpeg
runtime dependency.

Enable the caption API on the server, then run the AI gateway, speech services and media worker — either directly (see [woom-media/README.md](./woom-media/README.md)) or with the `captions` compose profile, which builds the services:

```bash
export CAPTION_TOKEN="$(openssl rand -hex 32)"
# Start WOOM with these variables too; provider keys belong to the AI service
export WOOM_AI_URL=http://127.0.0.1:6005
export WOOM_AI_TOKEN="$CAPTION_TOKEN"
docker compose --profile captions up -d --build
```

The caption endpoints are disabled when `CAPTION_TOKEN` is unset and never accept an ordinary user JWT.

With recordings enabled, a meeting participant can start background audio transcription from the meeting history. WOOM fetches the audio-only DASH fragments from Live777, extracts the original Opus packets in Rust, repackages them into independent 25-second Ogg/Opus chunks, sends them to Qwen, and falls back to DeepSeek per chunk when Qwen fails. No local decoding, re-encoding, resampling or `ffmpeg` executable is needed. Chunks retain 80 ms of decoder preroll marked as pre-skip, so providers warm up without repeating that audio in the transcript. DeepSeek receives multipart Ogg/Opus uploads at `/v1/tools/asr` (no model parameter; maximum 120 seconds and 8 MiB per request). The job status and transcript are persisted on the meeting record; minutes and transcript cleanup use this recording transcript when available, otherwise they use live captions. With `QWEN_API_KEY` configured, minutes and transcript cleanup use Qwen with DeepSeek fallback as well. Artifacts are cached (`?force=true` regenerates). Existing `MINUTES_*` settings continue to override the primary provider. Audio and transcript text are sent to the configured hosted providers.

### Admin console

Setting `ADMIN_USER` and `ADMIN_PASSWORD` together enables a built-in admin console at `/admin` (API under `/api/admin/*`). Signing in issues a 12-hour admin token that is held in session storage only; admin tokens are distinct from meeting user JWTs and neither is accepted by the other's API.

The console manages meeting records across all rooms:

- list every archived meeting with its room, duration and content counters
- inspect a full record: transcript, chat messages and cached LLM artifacts
- replay a meeting as a merged chat + transcript timeline (play/pause, 1x/2x/4x)
- generate or regenerate minutes and polished transcripts (requires `MINUTES_URL`/`MINUTES_MODEL`)
- permanently delete records (records otherwise accumulate forever)

The admin API answers 404 while the variables are unset, and the credentials are read at startup — changing them requires a restart. Serve WOOM over HTTPS before exposing the console to a network.

### Meeting recording

WOOM records meetings through the Live777 recorder (the bundled `liveion-main:local` image has it compiled in). The room owner toggles recording in the meeting controls; every publishing participant's stream is recorded to Live777 storage as fragmented MP4 with a DASH manifest, and participants joining or publishing mid-recording are picked up automatically. Everyone in the meeting sees a REC indicator while it runs. Recording stops when the owner toggles it off, when a publisher leaves, or when the meeting ends.

Recordings are attached to the archived meeting record: the room owner can play them from the room's meeting history, and admins from the console's Recordings tab (where entries can also be deleted). Playback runs through WOOM-authorized DASH proxies (`/room/{id}/records/{no}/playback/*`, admin variant under `/api/admin/`) gated by one-hour tickets. Publishers prefer H264, then VP9; the VP8 fallback cannot be recorded by Live777.

Storage notes: the Live777 container writes `./storage` (compose mounts a `live777-storage` volume); S3-compatible storage is configured on the Live777 side (`[recorder.storage]`). Deleting a recording in WOOM removes its metadata, its Live777 index row, and the media files (via `delete_files`; Live777 versions before that fix keep the files, so deployment-side retention like bucket lifecycle rules is still recommended).

### Data and deployment model

Rooms, meetings, participants, chat and meeting records are stored in an atomically replaced JSON file. Presence is ephemeral and is restored by client heartbeats after a restart.

The JSON store supports **one WOOM process only**. Do not share one file between replicas. Back up `DATA_FILE` and the configured `SECRET` together. A damaged or unknown-version data file prevents startup rather than being overwritten.

For Docker, `/data/woom.json` is the default and `/data` should be a persistent volume:

```bash
docker build -t woom .
docker volume create woom-data
docker run --rm --network woom -p 4000:4000 \
  -e SECRET \
  -e LIVE777_URL=http://live777:7777 \
  -e LOG_READ_TOKEN \
  -v woom-data:/data \
  woom
```

Only HTTP signaling is proxied through WOOM. WebRTC media still requires reachable ICE candidates. On NAT, Docker Desktop or public deployments, configure Live777's external candidates and UDP/TURN networking as appropriate; publishing only TCP port 7777 is not a general NAT solution.

For Fly.io, create the volume once in the configured region, set the secrets, then deploy:

```bash
fly volumes create woom_data --region nrt --size 1
fly secrets set SECRET="$(openssl rand -hex 32)"
fly secrets set LOG_READ_TOKEN="$(openssl rand -hex 32)"
fly secrets set LIVE777_TOKEN="your-upstream-token" # if required
fly deploy
```

## Release build

```bash
make
export SECRET="your-stable-production-secret"
./target/release/woom
```

`make` builds the WebApp before compiling the release binary. Cargo and npm both use their lockfiles in release and container builds.

## Tests

Format and lint the WebApp and E2E sources with Biome 2.6.4, ESLint and vue-tsc:

```bash
npm run format
npm run lint
```

Rust format, lint and unit/API/store tests:

```bash
npm run test:rust
```

Browser E2E tests use Chromium with fake media devices:

```bash
docker compose up -d
npx playwright install chromium
npm run test:e2e
```

The E2E server uses a test-only secret and in-memory storage. By default, Playwright starts the newly built binary rather than reusing whatever is already listening on port 4000. For an explicitly verified running server, opt in with:

```bash
E2E_REUSE_SERVER=true npx playwright test
```

The suite covers meeting and chat flows, authorization boundaries, media lifecycle, reconnect/recovery, video frame progress and PWA offline behavior.
