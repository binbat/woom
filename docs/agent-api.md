# Agent meeting API

The Agent API creates reusable meeting rooms, starts meeting instances, issues
WHIP publisher credentials and streams meeting lifecycle events over SSE.
It is served by `woom-api` under `/api`.

The machine-readable schema is [agent-api.openapi.json](agent-api.openapi.json).

## Configuration

Set an Agent token of at least 32 bytes and the externally reachable API origin:

```toml
[api]
public_url = "https://woom.example.com"

[auth]
agent_token = "replace-with-a-random-token"
```

The environment equivalents are `WOOM__AUTH__AGENT_TOKEN` and
`WOOM__API__PUBLIC_URL`. HTTPS is required for non-loopback public URLs.
Requests to management and SSE endpoints use:

```text
Authorization: Bearer <agent-token>
```

Publisher creation also returns a separate user JWT. Use that token for WHIP,
heartbeat and publisher leave requests. Agent user JWTs remain valid when OIDC
is enabled for browser users.

## Resource model

- `roomId` is the reusable meeting number, for example `123-456-789`.
- `meetingId` is the globally unique ID of one meeting instance in a room.
- `streamId` identifies one publisher's WHIP stream.
- `startedAt` is a Unix timestamp in seconds.
- `durationSecs` is the duration in seconds. It is `null` while a meeting or
  recording is active.

Meeting, archived-record and recording persistence uses `startedAt` and
`durationSecs`. No `endedAt` field is emitted.

Meetings have no dedicated host lifecycle. Any publisher, including the room
owner, may leave without ending the meeting; a meeting runs until its last
participant leaves or `POST /api/meetings/{meetingId}/end` ends it
explicitly. A meeting the owner never joined simply has no manager.

## Endpoints

| Method | Path | Purpose |
| --- | --- | --- |
| `POST` | `/api/rooms` | Create a reusable meeting number |
| `GET` | `/api/rooms/{roomId}` | Read room and active meeting state |
| `POST` | `/api/rooms/{roomId}/meetings` | Start a meeting and create its owner publisher |
| `POST` | `/api/meetings/{meetingId}/publishers` | Join an active meeting and create a publisher |
| `POST` | `/api/meetings/{meetingId}/publishers/{streamId}/heartbeat` | Refresh publisher liveness |
| `DELETE` | `/api/meetings/{meetingId}/publishers/{streamId}` | Leave and revoke a publisher |
| `POST` | `/api/meetings/{meetingId}/end` | End a meeting instance idempotently |
| `GET` | `/api/rooms/{roomId}/events` | Stream lifecycle events for one meeting number |
| `GET` | `/api/meetings/events` | Stream lifecycle events for all meeting instances |

Starting a meeting while its room already has an active meeting returns `409`
with error code `meeting_already_active`. Ending an already-ended meeting
returns `204` without emitting another event or revoking a newer meeting's
media sessions.

## Create and publish

```bash
export WOOM_URL="https://woom.example.com"
export AGENT_TOKEN="replace-with-a-random-token"

# Create a reusable meeting number.
curl -sS -X POST "$WOOM_URL/api/rooms" \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"topic":"AI review","password":"secret"}'

# Start its first meeting. Save the response for the publisher credentials.
curl -sS -X POST "$WOOM_URL/api/rooms/123-456-789/meetings" \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"name":"Owner bot","audio":true,"video":true}' \
  > meeting.json
```

A successful response has this shape:

```json
{
  "roomId": "123-456-789",
  "meetingId": "04ff2b7d-e33f-45f8-a64f-c26b1e76f3d0",
  "startedAt": 1760000000,
  "durationSecs": null,
  "publisher": {
    "userId": "agent",
    "streamId": "5e7fd3ed-634b-48f0-a28d-c63a55385ab7",
    "name": "Owner bot",
    "token": "user-jwt",
    "whipUrl": "https://woom.example.com/whip/5e7fd3ed-634b-48f0-a28d-c63a55385ab7",
    "heartbeatUrl": "https://woom.example.com/api/meetings/04ff2b7d-e33f-45f8-a64f-c26b1e76f3d0/publishers/5e7fd3ed-634b-48f0-a28d-c63a55385ab7/heartbeat",
    "heartbeatIntervalSecs": 15
  }
}
```

Use `publisher.whipUrl` and `publisher.token` with any WHIP client. Add another
publisher to the same instance with:

```bash
curl -sS -X POST "$WOOM_URL/api/meetings/04ff2b7d-e33f-45f8-a64f-c26b1e76f3d0/publishers" \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"name":"Guest bot","password":"secret","audio":true,"video":false}'
```

Pure WHIP clients should call `heartbeatUrl` with the publisher user JWT after
the WHIP connection is established, then repeat it at the returned interval:

```bash
curl -sS -X POST "$PUBLISHER_HEARTBEAT_URL" \
  -H "Authorization: Bearer $PUBLISHER_TOKEN"
```

The first heartbeat marks the publisher `connected` and emits one presence
snapshot so WebApp clients start WHEP playback. Later heartbeats only refresh
liveness. Deleting the publisher resource leaves the meeting and revokes its
media session:

```bash
curl -sS -X DELETE \
  "$WOOM_URL/api/meetings/$MEETING_ID/publishers/$STREAM_ID" \
  -H "Authorization: Bearer $PUBLISHER_TOKEN"
```

End the instance with the Agent token:

```bash
curl -sS -X POST "$WOOM_URL/api/meetings/$MEETING_ID/end" \
  -H "Authorization: Bearer $AGENT_TOKEN"
```

## Lifecycle SSE

Subscribe to every meeting instance in one reusable room:

```bash
curl -N "$WOOM_URL/api/rooms/123-456-789/events" \
  -H "Authorization: Bearer $AGENT_TOKEN"
```

Or subscribe to all meeting instances:

```bash
curl -N "$WOOM_URL/api/meetings/events" \
  -H "Authorization: Bearer $AGENT_TOKEN"
```

Meeting start:

```text
id: 12344
event: meeting.started
data: {"roomId":"123-456-789","meetingId":"04ff2b7d-e33f-45f8-a64f-c26b1e76f3d0","startedAt":1760000000}
```

Meeting end:

```text
id: 12345
event: meeting.ended
data: {"roomId":"123-456-789","meetingId":"04ff2b7d-e33f-45f8-a64f-c26b1e76f3d0","startedAt":1760000000,"durationSecs":1000}
```

SSE IDs are global outbox sequence numbers. On reconnection, send the last
received ID to replay later events before continuing with live delivery:

```bash
curl -N "$WOOM_URL/api/meetings/events" \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Last-Event-ID: 12345"
```

The server de-duplicates replay and live delivery, recovers from broadcast lag
through PostgreSQL and sends keep-alive comments every 15 seconds. Both streams
stay open across meeting instances.

## Errors

Management errors use a structured JSON body:

```json
{
  "error": {
    "code": "meeting_already_active",
    "message": "meeting already active"
  }
}
```

Common status codes are `400` for invalid input, `401` for invalid credentials,
`403` for publisher authorization failures, `404` for missing resources and
`409` for meeting-state or SSE-cursor conflicts.
