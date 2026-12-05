# AGENTS.md

Guidance for AI agents working on this repository.

## Project overview

WOOM is a self-hosted meeting service built on the
[Live777](https://github.com/binbat/live777) WebRTC engine (WHIP/WHEP).

- `src/` — Rust backend (axum). Serves the REST API (`/user/`, `/room/*`),
  reverse-proxies `/whip/*`, `/whep/*` and their `/session/*` resources to
  Live777, pushes room state over SSE (`/room/{id}/events`), and serves the
  WebApp. Media and room APIs require current active-participant
  authorization. SSE uses short-lived tickets from
  `POST /room/{id}/events/ticket`; `snapshot` and `message` events carry a
  per-room monotonically increasing `revision`. With `EVENTS_CABLE` enabled
  (off by default), every published event is also injected into a per-room
  `{roomId}-events` Live777 cable stream (`src/cable.rs`); active
  participants get `eventsStream` in `GET /room/{id}` and the WebApp
  (`webapp/components/use/cableEvents.ts`) receives the identical payloads
  and revisions on a WHEP datachannel instead of SSE. The cable requires
  the Live777 cable messages API (merged, no release yet — dev compose and
  CI e2e build a pinned live777 commit, see `LIVE777_REF` in
  `.github/workflows/test.yml` and `compose.yml`). It also
  requires a single-node
  woom↔live777 direct connection: cables do not bridge across liveman
  cascade nodes, so cluster deployments are unsupported for now. Live777
  reaps publisher-less events streams, so WHEP subscribes ensure the stream
  exists before forwarding and the client treats 404 as retryable (only
  401/403 are terminal); the inject queue is bounded (4096) and drops new
  events when full — loss converges via the full-state snapshots. Live-subtitle `caption`
  events share the same revision counter: partial segments are ephemeral,
  final segments persist per meeting (capped at 2000) and archive into
  records. Records also cache LLM artifacts and background ASR generated from
  recorded audio: `minutes`, `polishedTranscript`, and `audioTranscript`
  (`POST .../records/{no}/minutes`, `/cleanup`, and `/transcription`). Audio
  transcription runs in a background task, extracts Live777 DASH Opus packets
  with `mp4-atom` and remuxes 25-second Ogg/Opus chunks in Rust, uses Qwen with
  DeepSeek fallback (no local decoder or ffmpeg), and persists task status; minutes
  and cleanup prefer it when present. `?force=true` regenerates cached text.
- `src/store.rs` — Atomic domain commands and a single-process durable JSON
  store. Rooms, meeting instances, participants, chat, final caption
  segments and archived records are persisted with clone-on-write and
  atomic file replacement. The data file is versioned (currently 4);
  versions 1–3 are migrated on open. Presence is ephemeral with a
  45s TTL; participant offline reclamation uses a separate 24h TTL.
  `DATA_FILE=:memory:` is available for tests. Do not run multiple
  processes against one JSON file.
- `src/config.rs` — Environment configuration. `SECRET` is required and must
  contain at least 32 bytes. Other variables: `PORT` 4000, `LIVE777_URL`,
  `LIVE777_TOKEN`, `DATA_FILE` (default `./data/woom.json`), optional
  `LOG_READ_TOKEN` for admin-only diagnostic export, optional
  `CAPTION_TOKEN` enabling the caption-bot API, optional
  `EVENTS_CABLE` (unset/empty/`0`/`false` = off) dual-pushing room events
  over a Live777 cable datachannel (requires the cable messages API, on
  live777 main until 0.11.0 releases), and optional
  `QWEN_API_KEY`/`QWEN_API_BASE_URL`/`QWEN_TEXT_MODEL` enabling Qwen meeting
  minutes, transcript cleanup, live streaming ASR and live translation;
  `QWEN_REALTIME_*` selects the streaming endpoint/model and
  `CAPTION_STT_FALLBACK_WS_URL` selects the sherpa fallback. Live caption
  correction defaults to local Paraformer in caption-bot; `/caption/ai/correct`
  is the optional hosted Qwen correction endpoint. Optional DeepSeek fallback via
  `DEEPSEEK_API_KEY` or `MINUTES_FALLBACK_*`, legacy `MINUTES_*` primary
  overrides, post-meeting audio model selection via
  `POST_MEETING_ASR_MODEL`, and optional paired
  `ADMIN_USER` + `ADMIN_PASSWORD` enabling the admin console. Never log
  secrets, JWTs, SSE ticket query strings or room passwords.
- Admin console: `/admin` (SPA page) + `/api/admin/*` (API), both 404 while
  unset. Login exchanges the configured credentials for a 12h admin JWT
  (`AdminClaims` with `adm`), checked by a dedicated `admin_auth` middleware;
  admin tokens and user JWTs are distinct claims shapes and are mutually
  rejected. The console manages meeting records across all rooms
  (list/detail/delete, minutes/cleanup regeneration, timeline replay); record
  deletion is admin-only and persists without SSE events.
- Meeting recording (`src/recorder.rs`): the owner toggles recording per
  meeting; WOOM starts/stops the Live777 recorder per publishing WHIP stream
  (hooks: proxy session registration, leave/kick/end revocation, sweep
  reconcile). Entries persist in `data.recordings` and archive into
  `Record.recordings`. Playback proxies Live777 `/api/record/object/*` behind
  one-hour tickets (DASH players cannot send Authorization headers), streaming
  bodies and forwarding Range. Admin deletion also removes the Live777 index
  row and, on Live777 builds with the `delete_files` fix, the media files.
  Publishers prefer H264, then VP9, retaining all other supported codecs as
  fallbacks, including H265 and AV1 (the recorder rejects VP8 at start).
- `src/events.rs` — Per-room broadcast channels. Subscribe before taking the
  initial snapshot, deduplicate by revision, and recover from lag with a full
  snapshot. All state-changing API operations publish in commit order.
- Browser failures go to `POST /log` and are written as NDJSON on the
  `client_log` tracing target. Intake is intentionally anonymous but bounded
  and redacts sensitive fields. `GET /log` requires `LOG_READ_TOKEN` and exports
  the most recent 5000 in-memory entries as NDJSON with meeting/session filters
  for AI-assisted diagnosis. The buffer is cleared on restart.
- `webapp/` — Vue 3 + TypeScript + Vite + UnoCSS frontend (`<script setup>`
  SFCs). State uses module-level `ref`/`shallowRef` (`webapp/store/atoms.ts`),
  persisted settings (`webapp/store/setting.ts`), and localStorage for
  user/token (`webapp/lib/storage.ts`). Join passwords remain in memory only.
  Welcome/Meeting views are switched by `meetingId` in `webapp/app.vue`; the
  admin console (`pages/admin.vue`) is a third top-level view gated by
  `adminMode` (path `/admin`), with its token in sessionStorage.
- Meeting layouts (`webapp/components/layout.vue`): persisted `setting.layout`
  selects auto, grid or speaker. Pins are local to the meeting; shared screens
  take the main stage unless grid is selected or a participant is pinned.
  Speaker focus falls back to the designated presenter, first remote, then self;
  it does not follow microphone activity. A muted main `Player` reuses the stream
  emitted by a stable tile, with no additional WHEP subscription or audio output.
  Never reparent/remount tiles just to change layouts. A focused hidden remote
  replaces the last visible remote within the nine-tile limit; default video
  limits yield to focus, but explicit video overrides remain effective.
- WHIP/WHEP clients are framework-agnostic classes exposed through
  composables. Asynchronous start/stop/restart operations use generations so
  stale sessions cannot update current state. Both publishing and subscribing
  send the user bearer token; `/session/*` remains on the WOOM proxy.
- PWA: `webapp/public/sw.js` is a build-time template. Vite generates a
  content-versioned precache containing the app shell. Navigations are
  network-first; API/SSE/media signaling bypass the cache. Missing static
  assets return 404 rather than the SPA HTML fallback.
- `static/` — WebApp build output embedded into the Rust binary via rust-embed
  (`src/spa.rs`). `static/dist` is produced by `npm run build` and must exist
  before compiling.
- `caption-bot/` — Standalone Rust crate (own workspace and lockfile) building
  `woom-caption`, the live-captions worker. It polls `GET /caption/streams`
  (static `CAPTION_TOKEN` bearer, never a user JWT), WHEP-subscribes each
  speaker's audio directly from Live777 (bypassing the WOOM proxy, which
  requires participant auth), frames the original Opus packets as Ogg and
  streams them over an authenticated WebSocket to WOOM's `/caption/asr` AI gateway, and posts
  partial/final segments to `POST /room/{id}/caption`. WOOM calls Qwen realtime
  ASR and can fall back to the sherpa reference server at
  `caption-bot/scripts/sherpa_ws_server.py`; hosted correction/translation also
  run in WOOM, so provider keys are never passed to caption-bot. The WebApp
  overlay lives in `webapp/components/captions.vue`. The shared
  `crates/woom-audio` library handles Ogg framing without a codec dependency. PyAV inside the local model adapters decodes/resamples
  audio to 16 kHz mono. WOOM never decodes audio; the worker decodes a side copy
  to 16 kHz mono only for embedded Earshot VAD (`caption-bot/src/vad.rs`).
  VAD defaults on: 300 ms pre-roll, 64 ms onset confirmation and 800 ms trailing
  silence. `caption-bot/src/speech.rs` creates tasks only for speech, buffers
  audio during connection/final flushing (10 s cap), and drains final results
  before closing. Original Opus packets are uploaded without re-encoding.
  `CAPTION_VAD_ENABLED=false` restores continuous streaming. The bot builds
  vendored Opus statically via CMake; no system libopus is needed.
  The bot and the reference STT server have their own Dockerfiles and a
  `captions` compose profile. Biome/ESLint exclude `caption-bot/`; format,
  lint and test it with cargo inside that directory. By default, a local
  int8 Paraformer service revises each finalized Ogg/Opus utterance asynchronously
  by default (provisional prefix revisions are opt-in via
  `CAPTION_CORRECTION_INTERVAL_MS`); revisions reuse the Zipformer caption id,
  and the store replaces matching
  final segments so meeting archives do not contain duplicate lines. The
  captions compose profile sends Ogg/Opus to WOOM's authenticated
  `/caption/asr` gateway, which routes live recognition through Qwen
  Fun-ASR-Realtime with sherpa-onnx Zipformer fallback. WOOM translates final
  captions through Qwen with optional DeepSeek fallback. Live translation is off
  by default; participants opt in and WOOM translates only the unique
  target languages requested in each meeting. Each attendee chooses which
  available translation to display in their personal settings, and
  translations are attached to the caption event and archive record. Caption
  correction uses local sherpa-onnx Paraformer by default. WOOM's
  `/caption/ai/correct` endpoint makes hosted Qwen correction available without
  exposing provider keys to caption-bot. A locally hosted Qwen3-ASR model
  remains an optional correction service.
- `crates/woom-audio/` — Shared pure Rust Opus duration parsing, Ogg streaming
  muxing/validation and bounded utterance buffers. The root Rust workspace
  includes this crate; caption-bot depends on it via a path and its Docker
  build context must be the repository root.
- `tests/` — Playwright E2E tests and synthetic audio fixtures, see below.

## Build and run

External dependency: Live777/Liveion on port 7777.

```bash
docker compose up -d
npm ci
export SECRET="$(openssl rand -hex 32)"
npm run build          # required before the first backend compile
cargo run              # backend + production WebApp on :4000
npm run dev            # optional Vite development server on :5173

make                   # WebApp -> static/dist, then cargo build --release --locked
./target/release/woom
```

Keep `SECRET` stable across restarts. Docker uses `/data/woom.json` and expects
a persistent `/data` volume. See README for Live777 networking and upgrades.
The caption bot is optional and builds separately: `cargo run` inside
`caption-bot/` (needs CMake and a running WOOM AI gateway), or `docker compose --profile captions up -d --build`; see
`caption-bot/README.md`.

## Testing

- Rust format, Clippy and tests: `npm run test:rust`
- Browser codec and recovery regression tests: `npm run test:webrtc` (starts
  Vite and uses browser-local WebRTC peers; no Live777 or backend required).
- E2E (Playwright, Chromium only):

```bash
docker compose up -d
npx playwright install chromium
npm run test:e2e
E2E_REUSE_SERVER=true npx playwright test  # explicit opt-in to an existing server
```

E2E conventions:

- Tests cover core flows and regression paths and must stay green across
  refactors; update specs when behavior intentionally changes.
- Locate elements by `data-testid` only (never text/CSS classes). Add
  `data-testid` to new interactive elements.
- Browsers use fake media devices. Assert playback with
  `expectVideoPlaying()` in `tests/helper.ts`, which checks dimensions and
  advancing playback/decoded frames rather than element presence.
- Remote stream state and WebRTC recovery are asynchronous; use generous
  timeouts without replacing assertions with fixed sleeps.
- `tests/global-setup.ts` fails fast if Live777 is unreachable.
- Playwright uses an explicit test-only `SECRET` and `DATA_FILE=:memory:`.
  It does not reuse an existing server unless `E2E_REUSE_SERVER=true`.

## Code style

- Biome 2.6.4 handles formatting, general TS/JS checks and import organization
  (`biome.json`, same major tool version as Live777). ESLint 10 retains Vue
  essential and TypeScript semantic rules; `vue-tsc --noEmit` checks WebApp,
  Playwright and config types. Style: no semicolons, single quotes, 2-space
  indent, trailing commas only when multiline. Use `npm run format` for safe
  fixes and `npm run lint` for all checks; lint is part of `npm run build`.
- Rust must pass `cargo fmt --check` and
  `cargo clippy --all-targets -- -D warnings` (root crate; `caption-bot/` is a
  separate workspace — run the same checks inside it).
- Commits: Conventional Commits with scope, for example `feat(webapp): ...`,
  `fix(server): ...`, `test(e2e): ...`.
- CI: `.github/workflows/build.yml` (three-OS build),
  `.github/workflows/test.yml` (Rust quality, E2E, Docker smoke), and
  `.github/workflows/flyio.yml` (deploy only after reusable Build and Test
  workflows succeed).
