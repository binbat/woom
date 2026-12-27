# woom-caption-worker

Realtime caption media worker for WOOM v2.

For every `CaptionStreamKey` (`roomId + meetingNo + userId + streamId`), the
worker opens an independent WHEP subscription to Liveman/Liveion. It decodes a
side copy for VAD, retains pre-roll, detects utterance boundaries and packages
the original Opus packets as Ogg without re-encoding. Audio goes to
`woom-ai /v1/asr`; captions return through `woom-api`.

Stream-to-participant identity comes from WOOM. The worker does not mix audio,
record meetings or perform speaker diarization.

## Ownership and recovery

Each caption stream has a PostgreSQL lease in `woom_leases`. Only one active
owner may run its WHEP/ASR pipeline. The owner renews the lease during
reconciliation, stops if ownership is lost and releases it after the pipeline
ends. `caption.max_streams` bounds each process so another replica can claim
additional streams.

On shutdown, running pipelines are cancelled, allowed a bounded finalization
window and only then released. After `kill -9`, another replica can claim the
expired lease and reconnect with a bounded caption gap.

## Configuration

The worker reads the shared `woom.toml` and `WOOM__...` overrides:

| TOML field | Default | Description |
| --- | --- | --- |
| `caption.woom_url` | local API address | API discovery and caption writes |
| `auth.caption_token` | required | Matches the API caption token; at least 32 bytes |
| `liveman.url` / `liveman.token` | `http://localhost:7777` / empty | Media endpoint and bearer token |
| `liveman.turn_provider_id` | empty | Optional liveman TURN provider for meeting-scoped credentials |
| `ai.url` / `ai.token` | `http://127.0.0.1:6005` / required | Realtime ASR endpoint and token |
| `database.url` | required | Caption stream lease database |
| `api.instance_id` | random UUID | Explicit worker identity |
| `caption.max_streams` | `128` | Maximum owned pipelines per process |
| `caption.poll_interval_secs` | `3` | Discovery and ownership reconciliation |
| `caption.min_interval_ms` | `300` | Partial-caption throttle |
| `caption.vad.enabled` | `true` | Enable local VAD |
| `caption.vad.pre_roll_ms` | `300` | Audio retained before speech onset |
| `caption.vad.min_speech_ms` | `64` | Onset confirmation |
| `caption.vad.silence_ms` | `800` | Trailing silence before finalization |

For example, `WOOM__CAPTION__MAX_STREAMS=64` overrides `caption.max_streams`.

## Build and test

From the repository root:

```bash
cargo run --features captions --bin woom-caption-worker -- --config woom.toml
cargo test -p woom-caption-worker --all-targets -- --include-ignored
```

Rust and CMake are required; Opus is vendored and linked statically. No Python
or FFmpeg is required. Logs use `RUST_LOG=woom_caption_worker=debug`. Secrets
are not logged. Build the container with
`docker build -f woom-caption-worker/Dockerfile .`.

The all-in-one `woom` binary starts this worker when `caption.enabled = true`.
