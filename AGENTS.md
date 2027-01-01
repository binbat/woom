# AGENTS.md

Guidance for AI agents working on this repository.

## Project overview

WOOM is a self-hosted meeting service built on the
[Live777](https://github.com/binbat/live777) WebRTC engine (WHIP/WHEP).
The v2 architecture is multi-instance by design and has no compatibility mode
for the old single-process JSON deployment.

### Runtime services and binaries

- `woom-api` (`src/bin/woom-api.rs`) — Stateless REST, WebApp, SSE and
  WHIP/WHEP signaling. Any replica may handle any request. It does not run
  authoritative meeting workers or call AI providers directly.
- `woom-worker` (`src/bin/woom-worker.rs`) — Meeting supervision, recording
  reconciliation, outbox/cable dispatch, usage collection, keyword extraction,
  recording-stop jobs, audio transcription and minutes/cleanup artifacts.
  Workers acquire database leases, stop taking new work on SIGINT/SIGTERM and
  drain current work for up to 30 seconds.
- `woom-ai` (`src/bin/woom-ai.rs`, library in `woom-ai/`) — The only service
  that holds provider credentials or calls cloud/local models. It proxies
  complete realtime ASR audio streams and handles offline transcription,
  correction, translation, text generation, model selection, hotwords and AI
  usage. Native model runtimes remain downstream listeners.
- `woom-caption-worker` (`src/bin/woom-caption-worker.rs`, library in
  `woom-caption-worker/`) — Discovers caption streams through `woom-api`,
  subscribes over WHEP, runs VAD on a decoded side copy and sends original
  Ogg/Opus to `woom-ai /v1/asr`. Each `CaptionStreamKey`
  (`roomId + meetingNo + userId + streamId`) has one database-leased owner.
- `woom` (`src/bin/woom.rs`) — Optional all-in-one binary that runs API,
  worker and AI in one process, plus captions when `caption.enabled = true`.
  PostgreSQL and Liveman/Liveion remain external. Services retain their HTTP
  boundaries and separate implementations; `src/runtime.rs` is shared by the
  standalone and all-in-one launchers.
- Liveman manages Liveion nodes, media session routes, cascade, recording
  indexes and cluster metering. Liveion owns actual WebRTC sessions and media
  recording. Liveion failure requires client reconnection and starts a new
  recording segment.

All crates belong to the root Cargo workspace. The root package owns the five
binaries. `captions` enables the caption binary, `all-in-one` also enables
`woom`, and `local-speech` enables native sherpa-onnx streaming/correction in
`woom-ai`.

### Unified configuration

- `crates/woom-config` owns the typed TOML model, CLI arguments and
  `WOOM__...` environment overlay. `conf/woom.toml` documents every section.
  Every binary accepts `--config` (default `woom.toml`) and `-v`; a missing file
  uses defaults before environment overrides and validation.
- Environment names mirror TOML paths with double underscores, for example
  `WOOM__DATABASE__URL`, `WOOM__AI__QWEN_API_KEY` and
  `WOOM__CAPTION__VAD__SILENCE_MS`. Values are typed; arrays/objects use JSON.
  Empty/`null` clears optional values, and unknown/conflicting paths fail.
  Legacy environment variables are intentionally not read.
- `database.url` is required. `auth.secret` and `ai.token` must be at least 32
  bytes for services that use them. The optional Agent meeting API requires
  `auth.agent_token` (also at least 32 bytes) and `api.public_url`.
  `api.listen`, `worker.listen` and
  `ai.listen` are socket addresses; `ai.url` is the client endpoint.
  `caption.woom_url` defaults to the local API listener.
- `src/config.rs` validates and converts shared configuration into the API/worker
  runtime shape. `woom-ai/src/config.rs` does the same for provider settings.
  Secrets and database credentials must remain redacted in `Debug` output.
- Provider credentials belong only in AI configuration. Hotwords and production
  usage journals use PostgreSQL. Do not reintroduce legacy flat environment
  variables or per-provider environment parsers.

### Shared state and events

- PostgreSQL is the only production system of record. `src/store.rs` keeps
  room aggregates and runtime state in the `woom_state` JSONB row, guarded by
  `SELECT ... FOR UPDATE`. Commands clone, validate and commit the next state
  transactionally. Schema creation across Store, usage, AI and caption uses the
  shared `woom-schema-v2` PostgreSQL advisory lock so fresh replicas can start
  concurrently. This serializes aggregate writes across replicas; do not
  reintroduce file-backed or process-authoritative state.
- Meeting, archived-record and recording timelines persist `startedAt` plus
  `durationSecs`. A null duration means the meeting or recording is still
  active; archived records always have a duration. Legacy `endedAt` snapshots
  are converted on load using `endedAt - startedAt` (clamped to zero), while
  active entries stay null and an existing `durationSecs` takes precedence.
- Meetings have no dedicated host role. Any participant, including the room
  owner, may leave without ending the meeting; a meeting ends when its last
  participant leaves or on explicit end. Meetings without the owner present
  are valid and simply have no manager.
- `woom_outbox` is written in the same transaction as business state and the
  per-room monotonically increasing revision. Meeting snapshots can carry
  lifecycle metadata for Agent SSE at `/api/rooms/{roomId}/events` and
  `/api/meetings/events`; their SSE IDs use the global outbox sequence and
  support `Last-Event-ID` replay. `src/outbox.rs` replays new events on each API
  replica for local SSE subscribers. Cable delivery is leased per room. WebApp
  clients deduplicate by room revision and recover with snapshots.
- Media sessions, failed revocations, presence, translation preferences and
  room-node assignments are shared through the Store. `/session/*` therefore
  works across API replicas and recording reconciliation survives restarts.
  `src/cluster.rs` uses compare-and-set room assignment and actual unique WHIP
  stream counts for capacity estimates.
- Participant streams are typed entries (`ParticipantStream` with
  `StreamKind`: `camera` or `screen`) recorded at join/`register_screen` time.
  Policy decisions — the presence share stamp, the presenter gate, recording
  audio inclusion, usage purpose — read the stored kind, never the id format.
  An active share is expressed solely by the server-stamped presence
  `screenAt`; mic/camera states likewise arrive as
  `audioAt`/`videoAt` — presence carries no booleans. Clients
  report plain on/off states and the server stamps off→on transitions (0 =
  off), keeping stamps comparable across clients. Only the screen stamp is
  server truth (backed by registration); audio/video stamps are client claims
  and must never drive policy or metering — the media plane is the only fact
  there. The `-screen` id
  suffix survives only as the id-minting contract with the WebApp and in the
  legacy-snapshot migration. Legacy state loads through the single
  `migrate_legacy` entry.
- `src/execution.rs` owns `woom_leases`, `woom_jobs` and `woom_job_chunks`.
  New owners receive a larger epoch. Lease release does not reset epochs.
  Jobs are partitioned by AI endpoint so workers with different provider
  capabilities cannot claim each other's AI work. Claims, renewal, completion
  and retries are atomic.
- `src/job_runner.rs` executes recording reconciliation/stop, audio
  transcription and minutes/cleanup artifact jobs. Transcription persists each
  recognized chunk so a replacement worker can resume without repetition.
- `crates/woom-usage` provides the durable usage Journal. Production uses
  PostgreSQL; SQLite remains only for unit tests. Media and AI collectors are
  leased to prevent duplicate collection. Do not sum cumulative snapshots or
  token parent/subset metrics, and keep unknown/incomplete usage explicit.

### Recording and AI

- `src/recorder.rs` reconciles desired meeting recording modes against shared
  media sessions and Liveman state. Only a leased recording owner performs
  shared-mode start/stop operations. Recording-stop and finalization precede
  transcription.
- Retained audio/video and temporary minutes audio use Live777 DASH/S3-compatible
  storage. Temporary audio is deleted only after a transcript is durably saved.
- Audio transcription reads DASH Opus, remuxes independent <=5-second Ogg/Opus
  chunks in Rust and calls `woom-ai`. Minutes and cleanup are asynchronous
  `202` jobs; WebApp record views poll for the resulting artifact.
- AI supports Qwen, DeepSeek fallback and native Ollama text. Optional
  `local-speech` enables sherpa-onnx streaming ASR (6006) and correction (6007).
  AI HTTP/WS is authenticated on 6005; local model ports are trusted-network
  interfaces. Hotwords and usage are stored in PostgreSQL.
- Realtime ASR audio is fully proxied through `woom-ai`. VAD and
  stream-to-participant identity stay outside it. Diarization, when needed for
  mixed audio, is a model capability downstream of the AI service.

### WebApp and media proxy

- `webapp/` — Vue 3 + TypeScript + Vite + UnoCSS (`<script setup>` SFCs).
  Settings remain in localStorage; join passwords remain in memory. Server
  version changes clear stale storage after successful `/api/version` checks.
- `src/proxy.rs` forwards WHIP/WHEP and `/session/*` to Liveman/Liveion and
  rewrites mounted `Location` values. Both publishing and subscribing use user
  bearer tokens; shared media-session authorization is rechecked on mutation.
- `webapp/components/layout.vue` keeps auto/grid/speaker layouts. Shared
  screens take the main stage unless grid is selected or a participant is
  pinned. With simultaneous shares the stage goes to the most recently
  started one: the server stamps `screenAt` on screen presence (stable
  across heartbeats) and layout.vue selects the newest stamp as a pure
  function of presence data (streamId tie-break), so every client agrees on
  the stage without any component registration order. Do not reparent/remount
  tiles to change layouts. Local preview is
  mirrored except for rear cameras and screen sharing. Hidden overflow remotes
  retain audio-only WHEP subscriptions. On short landscape screens
  (`phone-landscape`, max-height 500px) the status row and control bar overlay
  the video stage; a stage tap toggles them, a tile double-tap pins, a
  horizontal swipe on the speaker view cycles focus, and phones auto-hide the
  chrome. Chat/members open as a right-side drawer there (scrim tap or
  swipe-right dismisses); elsewhere `webapp/components/mobile-sheet.vue`
  sheets dismiss by swiping or tapping their drag handle.
- `src/cable.rs` optionally injects outbox events into `{roomId}-events`.
  Datachannel cables do not bridge inter-node RTP cascades. Cable is an output
  transport, not the caption or event system of record.
- PWA navigations are network-first. API/SSE/media signaling bypass the cache;
  missing static assets return 404. `static/dist` is produced by `npm run build`
  and embedded into `woom-api` with rust-embed.

## Build and run

External dependencies: PostgreSQL and Liveman/Liveion (default port 7777).

```bash
docker compose up -d postgres live777
npm ci
cp conf/woom.toml woom.toml
export WOOM__AUTH__SECRET="$(openssl rand -hex 32)"
export WOOM__AUTH__CAPTION_TOKEN="$(openssl rand -hex 32)"
export WOOM__AI__TOKEN="$(openssl rand -hex 32)"
npm run build

cargo run --bin woom-api -- --config woom.toml
cargo run --bin woom-worker -- --config woom.toml
cargo run --bin woom-ai -- --config woom.toml
cargo run --features captions --bin woom-caption-worker -- --config woom.toml

# Or all services in one process:
cargo run --features all-in-one --bin woom -- --config woom.toml
```

Build independent binaries with `cargo build --release --locked --bins`.
Build all five with `cargo build --release --locked --features all-in-one --bins`.
`make` builds the WebApp and default root binaries; `make bins` builds all five,
and `make all-in-one` builds only `woom` plus the WebApp.

`compose.ha.yml` is the full two-replica example: two Liveman and Liveion,
two WOOM API/worker/AI/caption-worker instances, PostgreSQL, RustFS and Nginx.
`compose.yml --profile all-in-one` runs the single-process container; the
`captions` profile provides separate AI/caption containers.

## Testing

- Root Rust format, Clippy and tests (including PostgreSQL integration and AI
  no-default-feature tests):

  ```bash
  docker compose up -d postgres live777
  export WOOM_TEST_DATABASE_URL="postgresql://woom:woom@localhost:5432/woom"
  npm run test:rust
  cargo check --features all-in-one --bins
  ```

- Browser codec/recovery: `npm run test:webrtc` (no backend required).
- E2E (Playwright, Chromium default; Firefox opt-in):

  ```bash
  npx playwright install chromium
  npm run test:e2e
  npm run test:oidc
  E2E_REUSE_SERVER=true npx playwright test
  ```

E2E conventions:

- Locate elements by `data-testid` only. Add test IDs to new interactive elements.
- Browsers use fake media devices. Use `expectVideoPlaying()` in
  `tests/helper.ts` for decoded/advancing playback, not element presence.
- Remote media and WebRTC recovery are asynchronous; use generous timeouts
  without replacing assertions with fixed sleeps.
- Playwright creates and drops an isolated `woom_e2e_*` database per run and
  starts its own API, worker and AI. It reuses an existing server only with
  `E2E_REUSE_SERVER=true`; `E2E_EVENTS_CABLE=true` selects cable transport.
- Multi-instance tests marked `requires WOOM_TEST_DATABASE_URL` must stay
  enabled in normal development and CI. Add fault cases for duplicate owners,
  old-epoch writers, crashes around upstream calls, and graceful drain.

## Code style

- Biome handles formatting/general TS checks; ESLint retains Vue/TypeScript
  semantic rules; `vue-tsc --noEmit` checks types. Use `npm run format` for safe
  fixes and `npm run lint` for all checks; lint is part of `npm run build`.
- Rust must pass `cargo fmt --all --check` and
  `cargo clippy --workspace --all-targets -- -D warnings`.
- Commits use Conventional Commits with scope, for example
  `feat(server): ...`, `fix(worker): ...`, `test(e2e): ...`.
- Keep comments current when moving responsibilities between services. In
  particular, do not describe the API as a single process, the caption worker
  as a transcoder, or `woom-ai` as authentication-only.

## Usage metering

`src/usage.rs` collects authenticated Liveman and AI cumulative usage into the
PostgreSQL Journal. Media session attribution comes from shared, server-created
session mappings. Use `Client::scoped` with server-derived
meetingNo/participant context for every paid task, including keywords and
post-meeting jobs. `MeetingUsage` returns one report per meetingNo with decimal
string counters for SFU transport bytes, parent input/output tokens, monotonic
realtime-caption session milliseconds and ASR audio milliseconds. Token subsets
are not added twice, and replayed cumulative records replace rather than add.
`webapp/components/meeting-usage.vue` shows these four groups and participant
totals with BigInt formatting. Reports are bounded: at most 50,000 records and
100 audit attempts, with truncation exposed instead of a silent partial total.
WHIP/WHEP and caption-worker use the upstream ICE configuration directly.
Realtime checkpoints coalesce to one detached write per attempt, drained before
the final write, and count Opus samples incrementally;
internal caption/submitted counters do not mark empty provider usage complete.
Localize audit feature/status/completeness labels in `en` and `zh-CN`, with raw
fallbacks for future enum values. Do not show estimated prices in the meeting
UI. See [docs/usage.md](docs/usage.md).
