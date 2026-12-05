# woom-media

WOOM's media worker (formerly caption-bot). It polls `GET /caption/streams`,
subscribes to each speaker directly from Live777 over WHEP, detects speech with
Earshot VAD, and frames the original Opus packets as Ogg without re-encoding.
A decoded 16 kHz mono side copy is used only for VAD.

The worker sends speech to WOOM's authenticated `/caption/asr` WebSocket and
posts caption events to `POST /room/{id}/caption`. WOOM delegates model calls
to [woom-ai](../woom-ai/README.md). Model selection, correction audio buffering,
cloud keys, translation and text providers belong to woom-ai.

Partials are throttled; finals are posted immediately. Server-provided
`segmentId` values preserve identity across partial, final and revised events.
A final may defer translation until its revision arrives. On a disconnect,
the worker releases pending originals so translation can continue. A stopped
session drains finals/revisions in parallel with the next speech session
(15-second drain deadline, at most 16 drains per speaker); slow correction does
not block new audio. Discovery and caption posts carry the meeting number, so
a new meeting restarts pipelines and rejects late results from the old one.
WOOM resolves meeting keyword hints when opening `/caption/asr`; the media
worker contains no hotword extraction or provider registration logic.

## Configuration

Existing `CAPTION_*` media settings retain their names for compatibility.

| Variable | Default | Purpose |
| --- | --- | --- |
| `CAPTION_TOKEN` | required | WOOM caption bearer token, matching the server |
| `WOOM_URL` | `http://localhost:4000` | WOOM base URL |
| `LIVE777_URL` | `http://localhost:7777` | Direct Live777 WHEP base URL |
| `LIVE777_TOKEN` | unset | Optional upstream bearer token |
| `POLL_INTERVAL_SECS` | `3` | Stream discovery interval |
| `CAPTION_MIN_INTERVAL_MS` | `300` | Minimum interval between partial posts |
| `CAPTION_VAD_ENABLED` | `true` | Open tasks only for speech; false streams continuously |
| `CAPTION_VAD_PRE_ROLL_MS` | `300` | Retained audio before speech |
| `CAPTION_VAD_MIN_SPEECH_MS` | `64` | Onset confirmation |
| `CAPTION_VAD_SILENCE_MS` | `800` | Trailing silence before finishing a task |

Audio arriving during connection setup is buffered for up to 10 seconds;
previous sessions finalize independently. VAD can miss quiet speech; tune it or disable it for comparisons.
Only speech tasks (including pre-roll and trailing silence) upload audio.
Translation is off until participants opt in; WOOM requests only their unique
target languages after final correction completes.

## Run

With WOOM, Live777 and woom-ai configured:

```sh
cargo run --release --locked --manifest-path woom-media/Cargo.toml
```

Rust and CMake are required. Opus is vendored and linked statically. No Python
or FFmpeg is required. Logs use `RUST_LOG=woom_media=debug`; tokens are not logged.

From the repository root, `docker compose --profile captions up -d --build`
starts the worker, AI gateway and local speech services. The host WOOM must use
`WOOM_AI_URL=http://127.0.0.1:6005` and the matching AI token. See the root README.
Build the worker alone with `docker build -f woom-media/Dockerfile .`.

## Development

This is a separate Rust workspace:

```sh
cd woom-media
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
```

`main.rs` manages stream discovery, `whep.rs` receives audio, `vad.rs` detects
speech, `speech.rs` manages ASR tasks and disconnect recovery, `stt.rs` handles
WebSocket messages, `speaker.rs` posts/throttles captions, and `woom.rs` is the
WOOM HTTP client. No model or cloud-provider scripts live in this directory.
