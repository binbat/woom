# AGENTS.md

Guidance for AI agents working on this repository.

## Project overview

WOOM is a self-hosted meeting service built on the
[Live777](https://github.com/binbat/live777) WebRTC engine (WHIP/WHEP).

- `src/` — Rust backend (axum). Serves the REST API (`/user/`, `/room/*`),
  reverse-proxies `/whip/*`, `/whep/*` and their `/session/*` resources
  (including mounted `liveman` `Location` rewriting) to Live777 or `liveman`,
  pushes room state over SSE
  (`/room/{id}/events`), and serves the WebApp. Media and room APIs require
  current active-participant authorization. SSE uses short-lived signed JWT
  tickets (`EventTicketClaims`) from `POST /room/{id}/events/ticket`, distinct
  from user/admin bearer tokens and playback tickets; `snapshot` and `message`
  events carry a per-room monotonically increasing `revision`. With
  `EVENTS_CABLE` enabled (off by default), every published event is also
  injected into a per-room `{roomId}-events` Live777 cable stream
  (`src/cable.rs`); active participants get `eventsStream` in `GET /room/{id}`
  and the WebApp (`webapp/components/use/cableEvents.ts`) receives the
  identical payloads and revisions on a WHEP datachannel instead of SSE. The
  cable requires the Live777 cable messages API (pinned via `LIVE777_REF` in
  `.github/workflows/test.yml`, `compose.yml`, and
  `crates/woom-usage/Cargo.toml`, including `liveman` recorder & cable parity
  from `#567`/`#568`). On `liveman`, `{roomId}-events` co-locates on the preferred room
  node and injects go through `liveman`'s cable message endpoint up to that
  node's `sub_max`; datachannel cables still do not bridge across inter-node
  RTP cascades. Live777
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
  with `mp4-atom` and remuxes up to 5-second Ogg/Opus chunks with timestamps in Rust, uses Qwen with
  DeepSeek fallback (no local decoder or ffmpeg), and persists task status; minutes
  and cleanup prefer it when present. Chunks are merged by meeting time (not
  word timestamps). Successful empty ASR results skip silent chunks; an entirely
  silent recording completes with an empty transcript. Transcript updates invalidate text artifacts and guard
  against stale in-flight generation. `?force=true` regenerates cached text.
- `src/store.rs` — Atomic domain commands and a single-process durable JSON
  store. Rooms, meeting instances, participants, chat, final caption
  segments and archived records are persisted with clone-on-write and
  atomic file replacement. The data file is versioned (currently 4);
  versions 1–3 are migrated on open. Presence is ephemeral with a
  45s TTL; participant offline reclamation uses a separate 24h TTL.
  `DATA_FILE=:memory:` is available for tests. Do not run multiple
  processes against one JSON file.
- `src/cluster.rs` — Lightweight `liveman` cluster room node affinity
  (`MediaCluster`). Lazily probes `GET /api/nodes/` (caching `404`/`501` or
  non-array `200` standalone `liveion` responses permanently so single-node
  deployments pay zero ongoing overhead), excludes stopped and `pubMax = 0`
  drained nodes, deprioritizes `subMax = 0` subscriber-drained nodes when
  selecting preferred room nodes, pins a room's WHIP publishes and
  `{roomId}-events` creation to one preferred room node via `?nodes={alias}`
  while forwarding only the path on `/whip/{stream}` and `/whep/{stream}`
  (dropping all client query strings after reading `client` locally), and
  switches room nodes transparently on `422`/`502`/`503`/`504` before falling
  back unpinned. WHEP, `/session/*`, recording, and usage remain unpinned so
  `liveman` handles same-node preference, cross-node cascading, and session
  routing natively. Room node assignments are released inside `write_gate` on
  meeting end, inactive leave/kick, and `sweep`.
- `src/config.rs` — Environment configuration. `SECRET` is required and must
  contain at least 32 bytes. Other variables: `PORT` 4000, `WOOM_BIND_IP`
  (default `0.0.0.0`), `LIVEMAN_URL`/`LIVEMAN_TOKEN` (taking precedence over
  legacy `LIVE777_URL`/`LIVE777_TOKEN`), `DATA_FILE` (default
  `./data/woom.json`), optional
  `LOG_READ_TOKEN` for admin-only diagnostic export, optional
  `CAPTION_TOKEN` enabling the woom-media API, optional
  `EVENTS_CABLE` (unset/empty/`0`/`false` = off) dual-pushing room events
  over a Live777 cable datachannel (requires the cable messages API, on
  live777 main until 0.11.0 releases), and optional
  `WOOM_AI_URL`/`WOOM_AI_TOKEN` selecting the independent AI service. Provider
  configuration lives in `woom-ai::Config`; without a URL the same library runs
  bundled, with native inference disabled. Optional paired `ADMIN_USER` and
  `ADMIN_PASSWORD` enable the admin console. Optional all-or-nothing
  `WOOM_OIDC_ISSUER`, `WOOM_OIDC_CLIENT_ID`, `WOOM_OIDC_CLIENT_SECRET`, and
  `WOOM_PUBLIC_URL` enable standard OIDC Core 1.0 Authorization Code + PKCE
  (`S256`) login (`src/auth.rs`, `/auth/{config,login,callback,token,logout}`),
  disabling anonymous `POST /user/`, rejecting anonymous JWTs on REST and SSE,
  and deriving a stable `oidc:<sha256>` `user_id` while Live777 streams remain
  per-device UUIDs; HTTPS is required except loopback HTTP for local dev. Never
  log secrets, JWTs, SSE ticket query strings, cookies, authorization codes, or
  room passwords.
- `crates/woom-dev-oidc/` — Minimal in-memory `ES256` OIDC provider library and
  binary (`woom-dev-oidc`, `compose.yml` `--profile oidc`, port 4001) strictly
  for local development, Rust integration tests, and Playwright E2E
  (`playwright.oidc.config.ts`). **Not for production.**
- Admin console: `/admin` (SPA page) + `/api/admin/*` (API), both 404 while
  unset. Login exchanges the configured credentials for a 12h admin JWT
  (`AdminClaims` with `adm`), checked by a dedicated `admin_auth` middleware;
  admin tokens and user JWTs are distinct claims shapes and are mutually
  rejected. The console manages meeting records across all rooms
  (list/detail/delete, minutes/cleanup regeneration, timeline replay); record
  deletion is admin-only and persists without SSE events.
- Meeting recording (`src/recorder.rs`): the owner independently toggles
  retained audio-only recording (`/recording/audio`), audio/video recording
  (`/recording`), and temporary AI-minutes audio (`/recording/minutes`).
  Retained video or audio also supplies minutes; otherwise minutes-only
  entries are marked `transcriptionOnly`. WOOM switches per-stream modes as
  the switches change and starts/stops the Live777 recorder per publishing
  WHIP stream (hooks: proxy session registration, leave/kick/end revocation,
  sweep reconcile). Track selection uses Live777's `audio`/`video` flags
  (#552); dev compose and CI pin the merged upstream commit through
  `LIVE777_REF`. Entries carry `kind`, `minutes`, and `transcriptionOnly`,
  persist in `data.recordings`, and archive into `Record.recordings`.
  Meetings with minutes entries automatically transcribe after they end.
  Only after the transcript is durably saved are temporary entries deleted
  from Live777 and the record; retained media is never auto-deleted, and
  failed transcription leaves temporary audio available for retry. Once any
  temporary audio is deleted, the saved transcript can still generate
  minutes, but force re-transcription is rejected because the complete
  source no longer exists.
  Playback proxies Live777 `/api/record/object/*` behind one-hour signed JWT
  tickets (`PlaybackClaims`, distinct from user/admin bearer tokens and SSE
  tickets; DASH players cannot send Authorization headers), streaming
  bodies and forwarding Range. Admin deletion also removes the Live777 index
  row and, on Live777 builds with the `delete_files` fix, the media files.
  Publishers prefer H264, then VP9, retaining all other supported codecs as
  fallbacks, including H265 and AV1 (video recording rejects VP8 at start;
  audio-only recording can still use the stream's Opus track).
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
  The server embeds its version stamp once via `src/version.rs` (`WOOM_VERSION`,
  defaulting to Git describe with an 8-character short hash, and
  `WOOM_COMMIT_HASH` for Docker builds whose context excludes `.git`) and serves
  it at `GET /api/version` (`Cache-Control: no-store`). On startup, the WebApp
  fetches `/api/version` before initializing persisted settings, records it in
  `woom-version`, and clears all localStorage whenever the server version
  changes (leaving storage untouched when the check fails, e.g. offline PWA
  launches).
  Personal settings (language, layout and each participant's translation toggle/target language) stay in the `General`, `Media` and `Advanced` tabs of the Settings dialog. Shared owner-only meeting controls (recording and AI capture, lock meeting, presenter, end meeting, Meeting AI model choices, and ASR keywords) live in the owner-only in-call `Meeting` tab of the Settings dialog; creation-time recording and AI choices are meeting defaults. `Members` focuses on participant roster management (`mute-all` and `remove`).
  Welcome/Meeting views are switched by `meetingId` in `webapp/app.vue`; the
  admin console (`pages/admin.vue`) is a third top-level view gated by
  `adminMode` (path `/admin`), with its token in sessionStorage.
- Meeting layouts (`webapp/components/layout.vue`): persisted `setting.layout`
  selects auto, grid or speaker. Pins are local to the meeting; shared screens
  take the main stage unless grid is selected or a participant is pinned.
  Speaker focus falls back to the designated presenter, first remote, then self;
  it does not follow microphone activity. Local camera previews are mirrored
  with CSS unless the camera is rear-facing or sharing a screen; outgoing WHIP
  tracks are not transformed. A muted main `Player` reuses the stream emitted by
  a stable tile, with no additional WHEP subscription or audio output.
  Never reparent/remount tiles just to change layouts. A focused hidden remote
  replaces the last visible remote within the nine-tile limit; default video
  limits yield to focus, but explicit video overrides remain effective. Hidden
  overflow remotes still mount an audio-only WHEP subscriber so their speech
  remains audible beyond the nine-tile limit.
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
- `woom-media/` — Separate Rust workspace/binary, renamed from caption-bot.
  Polls caption streams with CAPTION_TOKEN, WHEP-subscribes directly to Live777,
  uses Earshot VAD on a decoded side copy, streams original Ogg/Opus through
  WOOM's authenticated `/caption/asr`, and posts captions. VAD defaults to
  300 ms pre-roll, 64 ms onset and 800 ms silence. Speech tasks buffer up to
  10 seconds while connecting. Stopped ASR sessions drain independently of the
  next utterance (15 s, max 16 per speaker). Discovery/posts bind to a meeting
  number so late results cannot cross meetings. Captions carry `startedAtMs`
  from queued audio capture time plus the gateway's sentence offset; persistence
  and display sort by speech time, retaining it across revisions. Provider keys and model logic are absent.
  Revised events reuse the same segment ID and release deferred translation;
  disconnect recovery releases pending original finals. Opus is vendored via
  CMake. Run cargo fmt, Clippy and tests in this separate workspace.
- `woom-ai/` — Separate Rust workspace owning AI providers, correction audio
  buffering and orchestration. `serve` exposes authenticated HTTP/WS on 6005;
  optional `local-speech` feature enables native sherpa-onnx `streaming` (6006)
  and `corrector` (6007). Main WOOM depends on it without native features.
  Supports Qwen, DeepSeek fallback and native Ollama text generation. Default
  correction is full offline int8 Paraformer-zh; corrections run once per final,
  reuse segment IDs and finish before translation. Optional local Qwen Python
  scripts live here. Native services need neither Python nor FFmpeg. Local
  model ports are trusted-network interfaces; gateway routes require AI token.
  MINUTES overrides affect meeting text only, never speech or translation.
  `Selection`/the safe configured model catalog support per-meeting live ASR,
  correction and translation, plus per-task recording transcription/minutes/cleanup.
  Owner updates require meetingNo and expected aiVersion; persisted aiHistory
  archives with the record. New ASR sockets capture settings without restarting
  media; running tasks finish using their captured config. Empty model IDs retain
  defaults/fallbacks, explicit IDs use only that configured model. Gateway HTTP/WS
  propagates selection/version headers and validates IDs against its own catalog.
  Translations publish as each language completes; per-language `translationTs`
  gives the selected language eight seconds of reading time on late delivery.
  Per-meeting DashScope hotword tables persist in WOOM_AI_VOCABULARY_FILE;
  registration happens outside the audio path and ended tables are pruned.
  Local Paraformer ignores contextual hints. `src/asr_keywords.rs` schedules
  terminology extraction every 30 s from changed final captions; owner manual
  terms take priority. Run fmt, Clippy, default and no-default-feature tests
  separately. See README
  for API, environment variables and opt-in real-model tests.
- `crates/woom-audio/` — Shared pure Rust Opus duration parsing, Ogg streaming
  muxing/validation and bounded utterance buffers. The root Rust workspace
  includes this crate; woom-media depends on it via a path and its Docker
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
`woom-media/` (needs CMake and a running WOOM AI gateway), or `docker compose --profile captions up -d --build`; see
`woom-media/README.md`.

## Testing

- Rust format, Clippy and tests: `npm run test:rust`
- Browser codec and recovery regression tests: `npm run test:webrtc` (starts
  Vite and uses browser-local WebRTC peers; no Live777 or backend required).
- E2E (Playwright, Chromium by default; opt-in Firefox with
  `E2E_FIREFOX=1 --project=firefox`):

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
  `cargo clippy --all-targets -- -D warnings` (root crate; `woom-media/` is a
  separate workspace — run the same checks inside it).
- Commits: Conventional Commits with scope, for example `feat(webapp): ...`,
  `fix(server): ...`, `test(e2e): ...`.
- CI: `.github/workflows/build.yml` (three-OS build),
  `.github/workflows/test.yml` (Rust quality, E2E, Docker smoke), and
  `.github/workflows/flyio.yml` (deploy only after reusable Build and Test
  workflows succeed).

## Usage metering

`src/usage.rs` collects authenticated liveman/node and woom-ai cumulative usage
into a separate SQLite journal. `crates/woom-usage` wraps the pinned upstream
`live777-usage` wire types, owns WOOM's SQLite journal and standard-cost rate
types, and records actual AI attempts; never sum
successive snapshots or token parent/subset metrics. `src/proxy.rs` persists
server-authorized Live777 session-to-meeting/participant mappings, and the
usage collector applies them before importing media records. Pass
server-derived meetingNo/participant context using `Client::scoped` for every
paid task, also background keywords and post-meeting work. Source failures and
unknown quantities must remain explicit. `webapp/components/meeting-usage.vue`
shows consumption units in owner/admin meeting records: speech audio duration
in seconds, provider text usage in tokens, and media transfer in bytes. Do not
show estimated prices or cost status in the meeting UI. See
[docs/usage-costs.md](docs/usage-costs.md). `LIVEMAN_URL`/`LIVEMAN_TOKEN` override
legacy upstream configuration in both WOOM and woom-media.
