# Meeting resource usage reporting

The meeting and admin views report consumed workload units by function, model,
and participant: speech audio duration in seconds, text usage in tokens, and
media transfer in bytes. They do not calculate or display prices. Collection
failures and incomplete records remain explicit. Meetings continue if usage
persistence fails.

## Media infrastructure

Use Live777/liveman with the usage API introduced in
https://github.com/binbat/live777/pull/539 and the journal fixes in https://github.com/binbat/live777/pull/540. Compose, CI, and `crates/woom-usage` all pin the same `live777` `main` commit (including #538, #539, #540, and #541); `docker/Dockerfile.live777` builds `live777` with the `usage` Cargo feature enabled, while `crates/woom-usage` consumes upstream `live777-usage` wire types and owns WOOM's durable `Journal` and standard-cost `Rate` accounting.
Configure each node's `[usage]` database and stable node ID, then liveman's
usage database and network cost rates. Configure its Coturn/Cloudflare provider
adapter there; WOOM needs no TURN provider keys or provider-specific queries.
See the upstream `docs/guide/usage.md` for full configuration, a Coturn collector,
measurement boundaries and the operator API.

Set `LIVEMAN_URL` and `LIVEMAN_TOKEN` on WOOM and woom-caption-worker. These take priority
over the compatible `LIVE777_URL`/`LIVE777_TOKEN` variables. Use an address
reachable from each process/container (host localhost is not container
localhost). All cluster signaling/control/recording requests go to liveman;
WebRTC media still connects directly to the selected SFU or TURN.

Existing standalone Live777 deployments remain supported; the service can
consume node usage directly, but TURN and unified network pricing require
liveman. The default development Compose does not enable metering or embed an
operator credential. Enable authenticated upstream usage explicitly.
`EVENTS_CABLE` currently requires a direct single-node connection; keep it off
when using liveman. This feature does not add cross-node cable routing.

WOOM persists a server-authorized mapping from each Live777 session ID to its
meeting number, participant and purpose when the WHIP/WHEP response registers
the session. Media usage sync joins records by session ID before import, so the
owner view can aggregate media and AI resource measurements by participant.
Browser-supplied attribution is never trusted. woom-caption-worker separately attributes
its internal WHEP audio pulls as `ai-audio`, not a participant's viewing traffic.
Resource IDs use `meetingNo`, never the reusable room ID. Participant WHEP usage
belongs to the viewer; the record also retains its subscribed stream ID.
Infrastructure cascade records without meeting metadata remain unallocated at
liveman. Legacy records from before the mapping existed and sessions lost before
correlation remain explicitly unattributed. WOOM does not yet request scoped
TURN credentials from liveman, so #538's per-meeting TURN attribution is not
active in the browser media path yet.

The collector polls every five seconds into the shared PostgreSQL journal, retaining
source identities and committing cursor advances atomically with measurements.
Replayed or out-of-order cumulative records never add the same bytes twice.
Media and AI source failures are displayed explicitly; a missing record/price
is not a zero cost. Node paths, packet overhead, delayed TURN analytics and
Coturn Redis Pub/Sub gaps are documented upstream and remain visible in the
record's status/completeness. The first implementation has no automatic invoice
reconciliation or automatic record retention deletion.

## AI accounting

`woom-ai` records each actual provider attempt at the adapter boundary, including
failed/timeout attempts and local fallbacks. Context crosses HTTP, multipart
and WebSocket gateway calls; bundled and independent modes share the same code.
The authenticated `/v1/usage?cursor=...` feed persists independently of caption
and HTTP response delivery, so a disconnected caller does not discard costs.
Interrupted calls survive restart as incomplete records.

Features: `realtime_asr`, `caption_correction`, `transcription`, `translation`,
`minutes`, `cleanup`, `keywords`. Correction attempts retain the utterance
operation ID; translations identify their target language in the purpose.
Meeting-configured tasks append `:ai-v<N>` to `context.purpose`; the matching
selection/version/change time is persisted in the meeting record's `aiHistory`.
Each task freezes that version at dispatch, and `model` still identifies the
actual provider response model. A post-meeting explicit model override retains
the meeting config version and records the actual chosen model on its attempts.
The artifact endpoints take an optional `modelId`: a catalog slot id such as
`primary`, `secondary` or `ollama`, never a free-form model name. Naming one
regenerates and replaces the stored artifact, so omitting it keeps the cached
result unless `force=true`.
Existing language sharing and deferred translation after correction remain in
place. Cached text avoids a provider call; forced regeneration records a new
attempt. Empty successful ASR still records usage. Every fallback attempt is
retained as platform cost; no retail retry/charging policy is applied.

Captured measurements include:

* `input.tokens`, `output.tokens` and provider-reported cached/uncached input.
* `input.audio.tokens`, `input.text.tokens`, `output.reasoning.tokens` when
  reported. These are subsets, not values to add to their parent totals.
* `audio.input.ms` from Fun-ASR usage duration, Qwen reported seconds,
  DeepSeek `duration_ms`, Paraformer and Zipformer processed duration, or
  successful native inference audio duration. The meeting view converts this
  common millisecond counter to seconds, so these speech models are comparable.
* `audio.submitted.ms` from the validated Opus packet timeline, separately
  from vendor billing duration. It includes submitted silence/preroll/overlap.

Raw audio, prompts, transcript content, API keys and full provider errors are
not stored in accounting records. Only the accounting usage object and request
identity are retained. Missing provider usage after timeout remains unknown.
Local services report model identity; compatible third-party adapters without
identity can be labeled using `LOCAL_ASR_MODEL`/`LOCAL_CORRECTION_MODEL`.
Local model usage is reported in processed audio units; CPU/GPU rental is not
estimated.

## Storage and configuration

| Variable | Default / purpose |
| --- | --- |
| `DATABASE_URL` | Shared production PostgreSQL database for media and AI usage journals |
| `WOOM_USAGE_DATABASE` / `WOOM_AI_USAGE_DATABASE` | Test-only local journal paths; production uses `DATABASE_URL` |
| `WOOM_AI_RATES_FILE` | Optional JSON model cost rates; absent means unpriced |
| `LIVEMAN_URL`, `LIVEMAN_TOKEN` | Preferred upstream cluster control and usage endpoint |
| `LOCAL_ASR_MODEL` | Fallback label for compatible local streaming providers |
| `LOCAL_CORRECTION_MODEL` | Fallback correction label, defaults to `paraformer-zh` |

Persist the independent AI `/data` volume. In Compose, a nonempty rates-file path
must refer to a mounted file inside the AI container. No paid API is called by
usage polling itself. Do not run several AI processes sharing one journal and
recovering each other's active attempts; give each instance its own journal.

Rates are a JSON array. This example is **illustrative, not a vendor quote**:

```json
[
  {"id":"example-qwen-input-v1","provider":"qwen","model":"qwen-plus",
   "feature":"","metric":"input.tokens","currency":"CNY",
   "unitQuantity":1000000,"unitCostNanos":800000000},
  {"id":"example-qwen-output-v1","provider":"qwen","model":"qwen-plus",
   "feature":"","metric":"output.tokens","currency":"CNY",
   "unitQuantity":1000000,"unitCostNanos":2000000000},
  {"id":"example-local-correction-v1","provider":"local","model":"paraformer-zh",
   "feature":"caption_correction","metric":"audio.input.ms","currency":"CNY",
   "unitQuantity":60000,"unitCostNanos":1000000}
]
```

Provider names are `qwen`, `deepseek`, `ollama`, `local` or
`openai-compatible` for a custom text endpoint. Actual response model identity
wins over requested identity. Model/feature may be empty to match all; more
specific selectors override the same metric. Each record freezes its applicable
rate version. Use provider-native billable measurements and disjoint token
categories: price total input OR its cached/uncached/audio/text breakdown, not
both. Currency amounts use integer billionths and u128 arithmetic; every record
rounds its own cost up to the next billionth, so a total can exceed one
rounded-up calculation by at most one unit per record. Totals are reported
separately per currency. Explicit zero rates mean zero standard cost; missing
prices do not. Monthly free tiers, discounts, minimum charges and taxes may
still make the provider invoice differ from standard cost.

## Queries and display

* Owner: `GET /room/{roomId}/usage?meetingNo=...` (omit meetingNo for the active meeting).
* Admin: `GET /api/admin/records/{meetingNo}/usage` with the existing admin token.

Responses include cumulative `records`, `standardCostNanos` per currency,
unpriced/incomplete counts and collection-source availability. Each cost line
contains its original metric, quantity and frozen rate. Meeting totals keep
increasing when authorized post-meeting transcription/minutes run. Ending or
reusing a room does not move historical usage to another meeting.

The meeting owner sees usage in archived meeting records. The in-call interface
has no usage panel. Admin record details expose the same report. Function/model
totals are grouped; participant rows aggregate recorded measurements by meeting
member. Expanding shows up to 100 audit records,
while the API returns the complete meeting view.
The page labels standard costs, missing prices and incomplete sources, and never
shows an unknown total as a confirmed zero. It does not turn the computed cost
into a balance deduction or stop a meeting.
