# woom-caption-worker

Realtime caption media worker for WOOM v2.

For every `CaptionStreamKey` (`roomId + meetingNo + userId + streamId`), the
worker opens an independent WHEP subscription to Liveman/Liveion. It decodes a
side copy for VAD, retains pre-roll, detects utterance boundaries and packages
the original Opus packets as Ogg without re-encoding. Audio goes directly to
`woom-ai-gateway /v1/asr`; captions return through `woom-api`.

This is a realtime media processing worker, not a transcoder, recorder or
speaker-diarization service. Stream-to-participant identity comes from WOOM.

## Ownership and recovery

Each caption stream has a PostgreSQL lease in `woom_leases`. Only one active
owner may run its WHEP/ASR pipeline. The owner renews the lease during
reconciliation, stops if ownership is lost and releases it after the pipeline
ends. `CAPTION_MAX_STREAMS` bounds each process so another replica can claim
additional streams.

On shutdown, running pipelines are cancelled, allowed a bounded finalization
window and only then released. After `kill -9`, another replica can claim the
expired lease and reconnect with a bounded caption gap.

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `WOOM_URL` | `http://localhost:4000` | `woom-api` discovery and caption writes |
| `CAPTION_TOKEN` | required | Matches the API caption token |
| `LIVEMAN_URL` | `http://localhost:7777` | Liveman/Liveion WHEP endpoint |
| `LIVEMAN_TOKEN` | empty | Media bearer token |
| `WOOM_AI_GATEWAY_URL` | `http://localhost:6005` | Direct realtime ASR endpoint |
| `WOOM_AI_GATEWAY_TOKEN` | required | At least 32 bytes |
| `DATABASE_URL` | required | Caption stream lease database |
| `WOOM_INSTANCE_ID` | random UUID | Explicit worker identity |
| `CAPTION_MAX_STREAMS` | `128` | Maximum owned pipelines per process |
| `POLL_INTERVAL_SECS` | `3` | Discovery and ownership reconciliation |
| `CAPTION_MIN_INTERVAL_MS` | `300` | Partial-caption throttle |
| `CAPTION_VAD_ENABLED` | `true` | Enable local VAD |
| `CAPTION_VAD_PRE_ROLL_MS` | `300` | Audio retained before speech onset |
| `CAPTION_VAD_MIN_SPEECH_MS` | `64` | Onset confirmation |
| `CAPTION_VAD_SILENCE_MS` | `800` | Trailing silence before finalization |

## Build and test

```bash
cargo run --release --locked
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets -- --include-ignored
```

Rust and CMake are required; Opus is vendored and linked statically. No
Python or FFmpeg is required. Logs use `RUST_LOG=woom_caption_worker=debug`.
Secrets are not logged. Build the container with
`docker build -f woom-caption-worker/Dockerfile .`.
