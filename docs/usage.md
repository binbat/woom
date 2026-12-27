# Per-meeting resource usage

WOOM reports usage for one meeting instance, identified by its unique
`meetingNo`. Reusing a room starts a different report. Ending a meeting does not
move its measurements to the next meeting, and authorized post-meeting
transcription, minutes and cleanup continue to update the original report.

The owner and admin interfaces show consumption only. Prices, prompts, audio,
transcript contents and provider credentials are not part of the meeting usage
report.

## Exact counters and units

The journal stores the latest cumulative revision of each media session or AI
attempt. Imports ignore replayed or out-of-order revisions, so successive
snapshots are never added together. A report reads one meeting's current records
in a single database statement and defensively keeps only each ID's highest
revision. Meeting aggregation uses `u128`; JSON represents every consumption
counter as a decimal string to avoid JavaScript's
53-bit integer limit. Session counts and record counts are JSON integers.

| Report field | Measurement boundary |
| --- | --- |
| `traffic.ingressBytes`, `traffic.egressBytes` | Sum of `sfu.transport.{ingress,egress}.bytes` for attributed participant media sessions. |
| `traffic.totalBytes` | SFU transport ingress plus egress. |
| `traffic.turnClient{Ingress,Egress}Bytes` | TURN client-side totals, reported separately from SFU transport. |
| `tokens.input`, `tokens.output` | Provider-reported parent input/output token counts from actual AI attempts. |
| `tokens.total` | Input plus output tokens. |
| `tokens.cachedInput`, `tokens.uncachedInput` | Cached-input breakdown; these subsets are not added to `tokens.total` again. |
| `realtimeCaptions.activeMs` | Sum of observed realtime-caption session elapsed times, including interrupted sessions up to their last checkpoint. Each session uses a monotonic clock from provider-ready until its final checkpoint. Parallel speakers are additive. |
| `realtimeCaptions.sessions`, `activeSessions` | Total and currently running sessions with active-time measurements. |
| `asr.processedAudioMs` | Provider/local-engine processed audio duration for realtime ASR, caption correction and recording transcription. |
| `asr.submittedAudioMs` | Duration of the validated Opus packet timeline submitted to those tasks, including submitted silence, preroll and overlap. |

SFU transport bytes include STUN, DTLS, SRTP/SRTCP and retransmissions, but not
IP/UDP/TCP headers. RTP payload, datachannel payload and TURN peer-side counters
are different views and are not added to SFU transport totals. Fractional
provider durations in seconds are rounded to the nearest millisecond; Opus
packet durations use the fixed 48 kHz sample timeline.

Realtime ASR checkpoints persist active time and submitted audio every five
seconds and once at session end. Each attempt has at most one detached journal
write; a busy write coalesces intermediate checkpoints until the next write or
the final checkpoint. Opus samples are counted incrementally as complete pages
arrive, without reparsing the session on the caption-forwarding loop. An active
session checkpoint is `pending`, never `complete`; only actual provider
measurements can complete it. A normal completed session therefore has its exact
final millisecond value. An abrupt process failure can lose the tail since the
last checkpoint; its record becomes `interrupted/incomplete` instead of being
presented as a complete measurement.

## Attribution and collection

WOOM persists a server-authorized mapping from each Live777 session ID to its
meeting number, participant and purpose when WHIP/WHEP signaling registers the
session. Participant WHEP traffic belongs to the viewer. Caption-worker audio
pulls use `ai-audio`; infrastructure cascade records without meeting metadata
remain unallocated at liveman. Browser-supplied attribution is not trusted.

Every AI provider attempt is recorded at the adapter boundary, including
failed, timed-out and fallback attempts. Server-derived meeting and participant
context crosses HTTP, multipart and WebSocket calls. Empty successful ASR still
records audio usage. Token subsets such as audio, text and reasoning tokens are
retained in raw records but never added to their parent totals.

The worker polls authenticated liveman/Liveion and WOOM AI usage feeds every
five seconds. Cursor advances and latest record revisions commit atomically in
the shared PostgreSQL journal. SQLite is used only by unit tests. Source health,
record completeness and the latest `observedAtMs` remain visible in the report;
a source failure or incomplete record is not treated as a confirmed zero.
A report reads at most 50,000 records and returns at most 100 `attempts`; both
limits are explicit (`recordsTruncated`, `recordCount` vs `attempts.length`)
rather than a silent partial total.

Use Live777/liveman with the usage API and journal fixes pinned by
`crates/woom-usage`, Compose and CI. `docker/Dockerfile.live777` builds Liveion
with its `usage` feature. Configure node IDs and usage storage upstream, plus
TURN provider collection when required. Set `liveman.turn_provider_id` to the
id from liveman's `[usage.turns]` to enable per-meeting TURN attribution:
WHIP/WHEP clients then receive scoped credentials from
`POST /api/usage/turn/credentials`, which persists the meeting/participant
context before the credentials leave liveman. `woom-caption-worker` requests
its own scope for `ai-audio` pulls. Without this setting, TURN allocation
records are unallocated at liveman and `turnClient*Bytes` stays zero.
If scoped credential issuance fails, the existing unscoped ICE servers remain
available for connectivity, and the meeting is permanently marked with
`turnAttributionIncomplete`. Browsers mark this directly through WOOM; the
caption-worker reports it through
`POST /room/{roomId}/caption/turn-attribution` with its caption token and the
active `meetingNo`. This makes potentially unallocated relay traffic explicit.
Diagnostic `turn-scope:*` marker records are excluded from the report.
See the upstream `docs/guide/usage.md` for those measurement boundaries and
collector settings.

## API

* Meeting owner: `GET /room/{roomId}/meetings/{meetingNo}/usage`
* Administrator: `GET /api/admin/records/{meetingNo}/usage`

The owner endpoint accepts both the active meeting and archived meetings owned
by the caller; the admin endpoint accepts both too. The meeting number is
mandatory. Responses have this shape:

```json
{
  "meetingNo": "01J...",
  "traffic": {
    "ingressBytes": "1024",
    "egressBytes": "2500",
    "totalBytes": "3524",
    "turnClientIngressBytes": "40",
    "turnClientEgressBytes": "60"
  },
  "tokens": {
    "input": "120",
    "output": "80",
    "total": "200",
    "cachedInput": "40",
    "uncachedInput": "80"
  },
  "realtimeCaptions": {
    "activeMs": "12345",
    "sessions": 2,
    "activeSessions": 0
  },
  "asr": {
    "processedAudioMs": "10500",
    "submittedAudioMs": "11000"
  },
  "participants": [],
  "attempts": [],
  "recordCount": 6,
  "incompleteRecords": 0,
  "observedAtMs": 1760000000000,
  "recordsTruncated": false,
  "turnAttributionIncomplete": false,
  "sources": {
    "media": { "available": true, "checkedAtMs": 1760000000000 },
    "ai": { "available": true, "checkedAtMs": 1760000000000 }
  }
}
```

`participants` applies the same four groups to each attributed participant;
meeting-level tasks with no participant remain under an empty participant ID.
`attempts` contains only each attempt's ID, feature, actual provider/model,
status and completeness for auditing and provider-fallback verification; it is
capped at 100 entries while `recordCount` is the number of latest journal
records behind the report. `recordsTruncated` means the bounded journal read
dropped records and the totals are partial. `turnAttributionIncomplete` means
scoped TURN credential issuance failed and relay traffic may be unallocated.
The WebApp displays exact byte/token values and millisecond-precision durations,
with human-readable byte units as an additional label.

## Configuration

| TOML field | Purpose |
| --- | --- |
| `database.url` | Shared production PostgreSQL database for usage and application state |
| `liveman.url`, `liveman.token` | Upstream cluster control and usage endpoint |
| `liveman.turn_provider_id` | liveman `[usage.turns]` id; enables scoped TURN credentials for per-meeting attribution |
| `ai.local_asr_model` | Fallback identity for a compatible local streaming provider |
| `ai.local_correction_model` | Fallback correction identity, default `paraformer-zh` |
| `ai.usage_rates_file` | Optional rates retained in raw internal audit records; not used by meeting totals |

Each field has a matching `WOOM__...` environment override. Usage polling does
not call a paid provider. Give each AI process its own local recovery journal;
production AI instances share the PostgreSQL journal but recover only attempts
from another process boot.
