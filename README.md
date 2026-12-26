# WOOM

WOOM is a self-hosted meeting service built on
[Live777](https://github.com/binbat/live777) WHIP/WHEP WebRTC.
Version 2 provides stateless API replicas, leased meeting workers, shared
PostgreSQL state, resumable AI jobs and a full two-replica deployment example.

> **v2 is a clean architecture break.** There is no JSON migration, legacy API
> adapter, bundled AI provider mode or mixed v1/v2 rolling upgrade. Install it
> against a fresh PostgreSQL database.

## Services

| Service | Responsibility |
| --- | --- |
| `woom-api` | Stateless REST, WebApp, SSE and WHIP/WHEP signaling |
| `woom-worker` | Meeting lifecycle, recording, outbox, transcription, minutes, cleanup, keywords and usage |
| `woom-ai-gateway` | All cloud/local model calls, real-time ASR proxy, correction, translation, hotwords and AI usage |
| `woom-caption-worker` | Per-stream WHEP audio, VAD, utterance segmentation and realtime captions |
| `liveman` | Liveion cluster routing, cascade, recording indexes and usage aggregation |
| `liveion` | Actual WebRTC media sessions and recording execution |

Production state lives in PostgreSQL. Media recordings use S3-compatible
object storage in clustered deployments. Liveion sessions and realtime ASR
connections are recoverable execution state, not transparently migrated
sessions: clients reconnect after a node failure and recording starts a new
segment.

## Quick start

Requirements: Rust, Node.js 26+, Docker, PostgreSQL and Liveman/Liveion.

```bash
docker compose up -d postgres live777
npm ci
export SECRET="$(openssl rand -hex 32)"
export CAPTION_TOKEN="$(openssl rand -hex 32)"
export WOOM_AI_GATEWAY_TOKEN="$CAPTION_TOKEN"
export DATABASE_URL="postgresql://woom:woom@localhost:5432/woom"
npm run build
```

Start the API and worker in separate terminals:

```bash
cargo run --bin woom-api      # WebApp + API on http://localhost:4000
cargo run --bin woom-worker   # meeting workers; health on :4002
```

Start the AI gateway in a third terminal:

```bash
cd woom-ai-gateway
cargo run                     # authenticated AI API on :6005
```

Provider credentials belong only in `woom-ai-gateway`. For local speech
models, see [woom-ai-gateway/README.md](./woom-ai-gateway/README.md).

Optional realtime captions:

```bash
cd woom-caption-worker
cargo run
```

The caption worker discovers speakers through WOOM, subscribes to each audio
stream over WHEP, performs VAD locally and sends original Ogg/Opus to the AI
gateway. It does not mix audio, re-encode media or hold cloud provider keys.

## Configuration

Common settings for `woom-api` and `woom-worker`:

| Variable | Default | Description |
| --- | --- | --- |
| `SECRET` | required | At least 32 bytes; signs user/admin/SSE/playback tokens |
| `DATABASE_URL` | required | Shared PostgreSQL database |
| `PORT` | `4000` | API listen port |
| `WOOM_WORKER_PORT` | `4002` | Worker health listen port |
| `WOOM_BIND_IP` | `0.0.0.0` | Listen address |
| `WOOM_INSTANCE_ID` | random UUID | Stable worker identity when explicitly assigned |
| `LIVEMAN_URL` | `http://localhost:7777` | Liveman/Liveion control-plane endpoint |
| `LIVEMAN_TOKEN` | empty | Media control-plane bearer token |
| `WOOM_AI_GATEWAY_URL` | `http://localhost:6005` | Independent AI gateway |
| `WOOM_AI_GATEWAY_TOKEN` | required | At least 32 bytes |
| `CAPTION_TOKEN` | empty | Enables authenticated caption ingestion/discovery APIs |
| `EVENTS_CABLE` | disabled | Optional room-event output over Live777 datachannel |
| `ADMIN_USER` / `ADMIN_PASSWORD` | unset | Enable the admin console and `/api/admin/*` |
| `LOG_READ_TOKEN` | unset | Enable admin diagnostic NDJSON export |

OIDC is optional. Set all of `WOOM_OIDC_ISSUER`, `WOOM_OIDC_CLIENT_ID`,
`WOOM_OIDC_CLIENT_SECRET` and `WOOM_PUBLIC_URL`. HTTPS is required except for
loopback development. OIDC disables anonymous user creation.

Provider settings such as `QWEN_API_KEY`, `DEEPSEEK_API_KEY`, `MINUTES_*`,
ASR/correction model IDs and `OLLAMA_*` belong in `woom-ai-gateway`. The AI
gateway also requires `DATABASE_URL` and `WOOM_AI_GATEWAY_TOKEN`.

Health endpoints:

- `GET /health/live`
- `GET /health/ready` — checks shared state; worker readiness fails during drain

## Multi-instance architecture

- API commands update shared state and `woom_outbox` in one PostgreSQL
  transaction. SSE replicas replay the same per-room revisions.
- Media sessions and room-node assignments are shared, so `/session/*` works
  across API replicas and recording reconciliation survives WOOM restarts.
- Workers acquire leases with monotonically increasing epochs. Old owners lose
  write eligibility. Recording, usage and keyword jobs have explicit owners.
  Jobs are partitioned by gateway endpoint so workers with different provider
  configurations cannot claim each other's AI work.
- Recording-stop jobs finish and finalize media before transcription starts.
  Audio-transcription jobs checkpoint each recognized chunk. Minutes and
  cleanup are asynchronous `202` jobs; record views poll for completion.
- Caption workers acquire one lease per `CaptionStreamKey`. Only the owner
  runs that WHEP/ASR pipeline. A lost lease stops the pipeline and another
  worker can take over.
- Worker shutdown removes readiness, stops new claims and drains for up to
  30 seconds. Expired leases allow recovery after `kill -9` or host failure.

`src/store.rs` currently serializes aggregate writes with a PostgreSQL row
lock. This favors correctness and simple migration of the domain model; it is
not a claim of unbounded write throughput.

## Full HA example

`compose.ha.yml` starts two instances of each WOOM service, two Liveman and
two Liveion nodes, PostgreSQL, RustFS and Nginx:

```bash
export SECRET="$(openssl rand -hex 32)"
export CAPTION_TOKEN="$(openssl rand -hex 32)"
export WOOM_AI_GATEWAY_TOKEN="$CAPTION_TOKEN"
docker compose -f compose.ha.yml up --build
```

Endpoints:

- WebApp/API: `http://localhost:4000`
- Worker health: `http://localhost:4002/health/ready`
- AI gateway: `http://localhost:6005`
- Liveman: `http://localhost:8888`
- RustFS console: `http://localhost:9001`

The example disables Liveman auto-recording because WOOM owns recording
intent. PostgreSQL and RustFS still need their own production backup and HA
policies. Nginx is an example load balancer, not a substitute for health
checks, TLS termination or production rate limiting.

## Recording and AI

The owner can independently enable retained video, retained audio and
temporary minutes audio. Each publishing WHIP stream is recorded by Live777.
Retained audio or video can also supply minutes; temporary audio is removed
only after its transcript is durably saved. Playback uses one-hour signed
tickets and supports HTTP Range requests.

Audio transcription extracts DASH Opus packets without FFmpeg, remuxes chunks
of at most five seconds and sends them to the AI gateway. Results are merged by
meeting time. Chunk timestamps provide up to five seconds of ordering
uncertainty, not word-level timing. Failed jobs retain source audio for retry.
Minutes and transcript cleanup use the recording transcript when available,
otherwise final live captions.

Live captions are returned as partial/final/revised segments. Final captions
are archived into meeting records. Translation and second-pass correction are
model tasks downstream of the gateway. VAD runs in the caption worker; speaker
identity comes from WOOM's stream-to-participant mapping, not voiceprints.

Cable events are an optional output transport. PostgreSQL outbox is the event
system of record; cable recording is not used for captions, minutes or HA.

## Tests

Start PostgreSQL and Live777 first, then run:

```bash
export WOOM_TEST_DATABASE_URL="postgresql://woom:woom@localhost:5432/woom"
npm run test:rust
npm run test:webrtc
npx playwright install chromium
npm run test:e2e
npm run test:oidc
```

Separate workspaces:

```bash
cd woom-ai-gateway && cargo fmt --check && cargo clippy --all-targets -- -D warnings
cd woom-ai-gateway && cargo test --all-targets && cargo test --no-default-features --all-targets
cd woom-caption-worker && cargo fmt --check && cargo clippy --all-targets -- -D warnings
cd woom-caption-worker && cargo test --all-targets -- --include-ignored
```

The suite includes real PostgreSQL tests for shared HTTP/media sessions,
transactional outbox, lease epochs, job checkpoints, single caption ownership,
worker-generated artifacts and graceful drain. E2E creates and drops an
isolated `woom_e2e_*` database and starts real WOOM API, worker and AI gateway
processes. Set `E2E_KEEP_DATABASE=true` to retain that database for debugging.
See [AGENTS.md](./AGENTS.md) for development
conventions and [docs/usage-costs.md](./docs/usage-costs.md) for metering.

## Security notes

Keep `SECRET`, database credentials and AI tokens stable and secret. Provider
keys belong only in the AI gateway. Never log JWTs, SSE/playback tickets,
cookies, authorization codes or room passwords. Local model ports are
trusted-network interfaces; public API and gateway traffic should use TLS.
