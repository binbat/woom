# WOOM

WOOM is a self-hosted meeting service built on
[Live777](https://github.com/binbat/live777) WHIP/WHEP WebRTC.
Version 2 provides stateless API replicas, leased meeting workers, shared
PostgreSQL state, resumable AI jobs and a full two-replica deployment example.

## Services and binaries

| Binary | Responsibility |
| --- | --- |
| `woom-api` | Stateless REST, WebApp, SSE and WHIP/WHEP signaling |
| `woom-worker` | Meeting lifecycle, recording, outbox, transcription, minutes, cleanup, keywords and usage |
| `woom-ai` | Cloud/local model calls, realtime ASR proxy, correction, translation, hotwords and AI usage |
| `woom-caption-worker` | Per-stream WHEP audio, VAD, utterance segmentation and realtime captions |
| `woom` | All-in-one process running API, worker, AI and optionally captions |

Liveman manages Liveion nodes, media routing, recording indexes and cluster
metering. Liveion owns WebRTC sessions and recording. PostgreSQL is the only
production system of record.

All Rust crates share one workspace. Build the API, worker and AI binaries with:

```bash
cargo build --release --locked --bins
```

Build every binary, including captions and the all-in-one executable, with:

```bash
cargo build --release --locked --features all-in-one --bins
# Or, after installing Node dependencies: make bins
# Build only the all-in-one executable: make all-in-one
```

The `local-speech` feature adds native Sherpa streaming ASR and correction to
`woom-ai`. The `captions` feature builds only the additional caption binary;
`all-in-one` includes captions and the `woom` binary.

## Quick start

Requirements: Rust, Node.js 26+, Docker, PostgreSQL and Liveman/Liveion.

```bash
docker compose up -d postgres live777
npm ci
cp conf/woom.toml woom.toml
export WOOM__AUTH__SECRET="$(openssl rand -hex 32)"
export WOOM__AI__TOKEN="$(openssl rand -hex 32)"
export WOOM__AUTH__CAPTION_TOKEN="$(openssl rand -hex 32)"
npm run build
```

Start the all-in-one process:

```bash
cargo run --features all-in-one --bin woom -- --config woom.toml
```

It serves the WebApp/API on port 4000, worker health on 4002 and AI on 6005.
Set `caption.enabled = true` to include realtime captions in the same process.
PostgreSQL and Liveman/Liveion remain external services.

For separate processes, run these commands in different terminals:

```bash
cargo run --bin woom-api -- --config woom.toml
cargo run --bin woom-worker -- --config woom.toml
cargo run --bin woom-ai -- --config woom.toml
cargo run --features captions --bin woom-caption-worker -- --config woom.toml
```

Provider credentials belong only in the AI configuration. See
[woom-ai/README.md](./woom-ai/README.md) for cloud providers and native models.

## Configuration

Every WOOM binary accepts `--config`, defaulting to `woom.toml`, and `-v` for
verbose logging. A missing file uses built-in defaults. The complete annotated
example is [conf/woom.toml](./conf/woom.toml).

Environment variables override TOML using the `WOOM__` prefix and double
underscores between fields:

```bash
export WOOM__DATABASE__URL="postgresql://woom:woom@localhost:5432/woom"
export WOOM__API__LISTEN="0.0.0.0:4000"
export WOOM__AI__QWEN_API_KEY="your-provider-key"
export WOOM__CAPTION__VAD__SILENCE_MS="900"
```

Overrides are type-checked: booleans use `true`/`false`, numeric fields require
numbers, and arrays/objects use JSON. Empty or `null` clears optional values.
Unknown and conflicting paths are rejected. Errors identify the variable without
printing its value. Legacy flat environment variables are not read.

Important sections:

| TOML section | Main settings |
| --- | --- |
| `[api]` | `listen`, `public_url`, stable `instance_id` |
| `[worker]` | Worker health `listen` address |
| `[database]` | Required shared PostgreSQL `url` |
| `[liveman]` | Media control-plane `url` and `token` |
| `[auth]` | Required JWT `secret`, optional Agent/caption/log-reader tokens |
| `[admin]` | Paired admin `user` and `password` |
| `[oidc]` | Issuer/client settings; also requires `api.public_url` |
| `[events]` | Optional Live777 datachannel output with `cable` |
| `[ai]` | AI client/server addresses, token and provider settings |
| `[caption]` | Caption discovery, limits, polling and VAD |
| `[log]` | Log level; command-line `-v` takes precedence |

`auth.secret` and `ai.token` must contain at least 32 bytes. `database.url` is
required by every binary. `woom-api`, `woom-worker` and `woom` require
`auth.secret`; `woom-ai` and caption workers require `ai.token`.

The optional Agent meeting API uses `auth.agent_token` (at least 32 bytes) and
requires `api.public_url`. It provides room/meeting management, WHIP publisher
credentials and lifecycle SSE. See [Agent API](docs/agent-api.md) and its
[OpenAPI 3.1 definition](docs/agent-api.openapi.json).

OIDC is optional. Set all of `oidc.issuer`, `oidc.client_id`,
`oidc.client_secret` and `api.public_url`. HTTPS is required except for
loopback development. OIDC disables anonymous user creation.

Health endpoints:

- API and worker: `GET /health/live` and `GET /health/ready`
- AI: `GET /health`

Worker readiness fails during graceful drain.

## Docker Compose

The default Compose file provides PostgreSQL and Live777. Separate AI/caption
containers use the `captions` profile:

```bash
export WOOM__AUTH__SECRET="$(openssl rand -hex 32)"
export WOOM__AUTH__CAPTION_TOKEN="$(openssl rand -hex 32)"
export WOOM__AI__TOKEN="$WOOM__AUTH__CAPTION_TOKEN"
docker compose --profile captions up -d --build
```

Run the all-in-one container with:

```bash
docker compose --profile all-in-one up -d --build woom
```

`compose.ha.yml` starts two instances of each WOOM service, two Liveman and
Liveion nodes, PostgreSQL, RustFS and Nginx:

```bash
docker compose -f compose.ha.yml up --build
```

The HA example exposes WebApp/API on 4000, worker health on 4002, AI on 6005,
Liveman on 8888 and the RustFS console on 9001.

## Recording and AI

The owner can independently enable retained video, retained audio and
temporary minutes audio. Temporary audio is removed only after its transcript
is durably saved. Playback uses one-hour signed tickets and supports HTTP Range.

Audio transcription extracts DASH Opus packets without FFmpeg, remuxes chunks
of at most five seconds and sends them to `woom-ai`. Minutes and cleanup are
asynchronous `202` jobs. Live captions use partial/final/revised segments;
VAD and stream-to-participant identity stay in the caption worker.

The all-in-one binary retains the authenticated AI HTTP boundary internally.
This keeps job partitioning, usage accounting and provider credentials aligned
with separate deployments.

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

The Rust command checks the complete workspace and also tests `woom-ai` without
default features. E2E creates and drops an isolated `woom_e2e_*` database and
starts real API, worker and AI processes. Set `E2E_KEEP_DATABASE=true` to retain
the database or `E2E_EVENTS_CABLE=true` to test cable transport.

See [AGENTS.md](./AGENTS.md) for development conventions and
[docs/usage.md](./docs/usage.md) for per-meeting metering.

## Security notes

Keep JWT secrets, database credentials and AI tokens stable and secret. Provider
keys belong only in AI configuration. Never log JWTs, SSE/playback tickets,
cookies, authorization codes or room passwords. Local model ports are
trusted-network interfaces; public API and AI traffic should use TLS.
