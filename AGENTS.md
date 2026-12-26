# AGENTS.md

Guidance for AI agents working on this repository.

## Project overview

WOOM is a self-hosted meeting service built on the
[Live777](https://github.com/binbat/live777) WebRTC engine (WHIP/WHEP).
The v2 architecture is multi-instance by design and has no compatibility mode
for the old single-process JSON deployment.

### Runtime services

- `woom-api` (`src/bin/woom-api.rs`) — Stateless REST, WebApp, SSE and
  WHIP/WHEP signaling. Any replica may handle any request. It does not run
  authoritative meeting workers or call AI providers directly.
- `woom-worker` (`src/bin/woom-worker.rs`) — Meeting supervision, recording
  reconciliation, outbox/cable dispatch, usage collection, keyword extraction,
  recording-stop jobs, audio transcription and minutes/cleanup artifacts.
  Workers acquire database leases, stop taking new work on SIGINT/SIGTERM and
  drain current work for up to 30 seconds.
- `woom-ai-gateway/` — Separate Rust workspace/binary. The only service that
  holds provider credentials or calls cloud/local models. It proxies complete
  real-time ASR audio streams and also handles offline transcription,
  correction, translation, text generation, model selection, hotwords and AI
  usage. Native model runtimes remain downstream services.
- `woom-caption-worker/` — Separate Rust workspace/binary. Discovers caption
  streams through `woom-api`, subscribes to each audio stream over WHEP, runs
  VAD on a decoded side copy, segments utterances and sends original Ogg/Opus
  to `woom-ai-gateway /v1/asr`. Caption text returns through `woom-api`.
  Each `CaptionStreamKey` (`roomId + meetingNo + userId + streamId`) has one
  active owner protected by a database lease. Loss of a lease stops the
  pipeline; clean shutdown releases it after the pipeline ends.
- Liveman manages Liveion nodes, media session routes, cascade, recording
  indexes and cluster metering. Liveion owns actual WebRTC sessions and media
  recording. Liveion failure requires client reconnection and starts a new
  recording segment; it is not transparent session migration.

### Shared state and events

- PostgreSQL is the only production system of record. `src/store.rs` keeps
  room aggregates and runtime state in the `woom_state` JSONB row, guarded by
  `SELECT ... FOR UPDATE`. Commands clone, validate and commit the next state
  transactionally. This serializes aggregate writes across replicas; do not
  reintroduce file-backed or process-authoritative state.
- `woom_outbox` is written in the same transaction as business state and the
  per-room monotonically increasing revision. `src/outbox.rs` replays new
  events on each API replica for local SSE subscribers. Cable delivery is
  leased per room. Clients deduplicate by revision and recover with snapshots.
- Media sessions, failed revocations, presence, translation preferences and
  room-node assignments are shared through the Store. `/session/*` therefore
  works across API replicas and recording reconciliation survives API/worker
  restarts. `src/cluster.rs` uses compare-and-set room assignment and actual
  unique WHIP stream counts for capacity estimates.
- `src/execution.rs` owns `woom_leases`, `woom_jobs` and `woom_job_chunks`.
  New owners receive a larger epoch. Lease release does not reset epochs.
  Jobs are partitioned by their AI gateway endpoint, so workers with different
  provider capabilities cannot claim each other's AI work. Job claims, renewal,
  completion and retries are atomic; failed or expired work can be claimed by
  another worker on the same queue.
- `src/job_runner.rs` executes recording reconciliation/stop, audio
  transcription and minutes/cleanup artifact jobs. Transcription persists each recognized audio
  chunk so a replacement worker can resume without repeating completed work.
  Force-regenerating a completed job clears old checkpoints.
- `crates/woom-usage` provides the durable usage Journal. Production uses
  PostgreSQL; SQLite remains only for unit tests. Media and AI collectors are
  leased to prevent duplicate collection. Do not sum cumulative snapshots or
  token parent/subset metrics, and keep unknown/incomplete usage explicit.

### Recording and AI

- `src/recorder.rs` reconciles desired meeting recording modes against shared
  media sessions and Liveman state. Only a leased recording owner performs
  shared-mode start/stop operations. API hooks enqueue recording-stop jobs;
  stopping and finalizing recording precedes transcription.
- Retained audio/video and temporary minutes audio use Live777 DASH/S3-compatible
  storage. Temporary audio is deleted only after a transcript is durably saved.
- Audio transcription reads DASH Opus, remuxes independent <=5-second Ogg/Opus
  chunks in Rust and calls the AI gateway. Minutes and cleanup are asynchronous
  `202` jobs; WebApp record views poll for the resulting artifact.
- The AI gateway supports Qwen, DeepSeek fallback and native Ollama text.
  Optional `local-speech` enables sherpa-onnx streaming ASR (6006) and
  correction (6007). Gateway HTTP/WS is authenticated on 6005; local model ports
  are trusted-network interfaces. Hotwords and usage are stored in PostgreSQL.
- Real-time ASR audio is fully proxied through the gateway, not direct from
  caption-worker to the provider. VAD and stream-to-participant identity stay
  outside the gateway. Diarization, when needed for mixed audio, is a model
  capability downstream of the gateway.

### WebApp and media proxy

- `webapp/` — Vue 3 + TypeScript + Vite + UnoCSS (`<script setup>` SFCs).
  Settings remain in localStorage; join passwords remain in memory. Server
  version changes clear stale storage after successful `/api/version` checks.
- `src/proxy.rs` forwards WHIP/WHEP and `/session/*` to Liveman/Liveion and
  rewrites mounted `Location` values. Both publishing and subscribing use user
  bearer tokens; shared media-session authorization is rechecked on mutation.
- `webapp/components/layout.vue` keeps auto/grid/speaker layouts. Shared
  screens take the main stage unless grid is selected or a participant is
  pinned. Do not reparent/remount tiles to change layouts. Local preview is
  mirrored except for rear cameras and screen sharing; outgoing tracks are not
  transformed. Hidden overflow remotes retain audio-only WHEP subscriptions.
- `src/cable.rs` optionally injects outbox events into `{roomId}-events`.
  Datachannel cables do not bridge inter-node RTP cascades. The inject queue is
  bounded and snapshots provide convergence. Cable is an output transport,
  not the caption or event system of record.
- PWA navigations are network-first. API/SSE/media signaling bypass the cache;
  missing static assets return 404. `static/dist` is produced by `npm run build`
  and embedded into `woom-api` with rust-embed.

## Build and run

External dependencies: PostgreSQL and Liveman/Liveion (default port 7777).

```bash
docker compose up -d postgres live777
npm ci
export SECRET="$(openssl rand -hex 32)"
export CAPTION_TOKEN="$(openssl rand -hex 32)"
export WOOM_AI_GATEWAY_TOKEN="$CAPTION_TOKEN"
export DATABASE_URL="postgresql://woom:woom@localhost:5432/woom"
npm run build                       # required before compiling woom-api
cargo run --bin woom-api           # WebApp + API on :4000
cargo run --bin woom-worker        # meeting workers, health on :4002

# Independent AI gateway, in its own workspace
cd woom-ai-gateway && cargo run    # API on 6005
```

`DATABASE_URL`, `SECRET` and `WOOM_AI_GATEWAY_TOKEN` are required by the
production binaries. `WOOM_AI_GATEWAY_URL` defaults to `http://localhost:6005`.
`LIVEMAN_URL`/`LIVEMAN_TOKEN` select the media control plane. Provider keys
belong only in `woom-ai-gateway`. There is no `DATA_FILE` or bundled provider
mode.

`compose.ha.yml` is the full two-replica example: two Liveman and Liveion,
two WOOM API/worker/AI-gateway/caption-worker instances, PostgreSQL, RustFS and
Nginx. Configure `SECRET`, `CAPTION_TOKEN` and `WOOM_AI_GATEWAY_TOKEN`, then run
`docker compose -f compose.ha.yml up --build`. The example disables Liveman
auto-recording because WOOM owns meeting recording intent.

## Testing

- Root Rust format, Clippy and tests (including PostgreSQL integration tests):

  ```bash
  docker compose up -d postgres live777
  export WOOM_TEST_DATABASE_URL="postgresql://woom:woom@localhost:5432/woom"
  npm run test:rust
  ```

- Separate workspaces:

  ```bash
  cd woom-ai-gateway && cargo fmt --check && cargo clippy --all-targets -- -D warnings
  cd woom-ai-gateway && cargo test --all-targets && cargo test --no-default-features --all-targets
  cd woom-caption-worker && cargo fmt --check && cargo clippy --all-targets -- -D warnings
  cd woom-caption-worker && cargo test --all-targets -- --include-ignored
  ```

- Browser codec/recovery: `npm run test:webrtc` (no backend required).
- E2E (Playwright, Chromium default; Firefox opt-in):

  ```bash
  npx playwright install chromium
  npm run test:e2e                 # starts woom-api and woom-worker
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
  starts its own API, worker and AI gateway.
  It reuses an existing server only with `E2E_REUSE_SERVER=true`.
- Multi-instance tests marked `requires WOOM_TEST_DATABASE_URL` must stay
  enabled in normal development and CI. Add fault cases for duplicate owners,
  old-epoch writers, crashes around upstream calls, and graceful drain.

## Code style

- Biome handles formatting/general TS checks; ESLint retains Vue/TypeScript
  semantic rules; `vue-tsc --noEmit` checks types. Use `npm run format` for safe
  fixes and `npm run lint` for all checks; lint is part of `npm run build`.
- Root Rust must pass `cargo fmt --check` and
  `cargo clippy --workspace --all-targets -- -D warnings`. Run the same checks
  separately in `woom-ai-gateway/` and `woom-caption-worker/`.
- Commits use Conventional Commits with scope, for example
  `feat(server): ...`, `fix(worker): ...`, `test(e2e): ...`.
- Keep comments current when moving responsibilities between services. In
  particular, do not describe the API as a single process, the caption worker
  as a transcoder, or the AI gateway as authentication-only.

## Usage metering

`src/usage.rs` collects authenticated Liveman and AI cumulative usage into the
PostgreSQL Journal. Media session attribution comes from shared, server-created
session mappings. Use `Client::scoped` with server-derived
meetingNo/participant context for every paid task, including keywords and
post-meeting jobs. `webapp/components/meeting-usage.vue` shows consumption
units in owner/admin records: audio seconds, text tokens and media bytes.
Do not show estimated prices in the meeting UI. See `docs/usage-costs.md`.
