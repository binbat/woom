export interface AiSelection {
  realtimeAsr: string
  correction: string
  translation: string
  transcription: string
  minutes: string
  cleanup: string
}
export type AiStage = keyof AiSelection
export type AiCatalog = Record<AiStage, { id: string; label: string }[]>
export const defaultAiSelection = (): AiSelection => ({
  realtimeAsr: '',
  correction: '',
  translation: '',
  transcription: '',
  minutes: '',
  cleanup: '',
})

interface Room {
  roomId: string
  owner: string
  topic: string
  locked: boolean
  presenter: string
  muteAllAt: number
  createdAt: number
}

interface Meeting {
  ai: AiSelection
  aiVersion: number
  meetingNo: string
  roomId: string
  startedAt: number
  durationSecs?: number
  maxConcurrent: number
  asrKeywords?: string[]
  generatedAsrKeywords?: string[]
  /** set while meeting audio/video is being recorded */
  recordingAt?: number | null
  /** set while retained meeting audio is being recorded */
  audioRecordingAt?: number | null
  /** set while temporary audio is captured for AI minutes */
  minutesRecordingAt?: number | null
}

type ParticipantStreamKind = 'camera' | 'screen'

interface ParticipantStream {
  id: string
  kind: ParticipantStreamKind
}

interface Participant {
  userId: string
  name: string
  role: 'owner' | 'member'
  joinAt: number
  leaveAt?: number
  streams?: ParticipantStream[]
}

interface RoomDetail extends Room {
  meeting: Meeting | null
  participants: Participant[]
  /**
   * Live777 stream id carrying this room's events over a cable datachannel;
   * present only when the server has events.cable enabled and the caller is
   * an active participant. When absent, fall back to SSE room events.
   */
  eventsStream?: string
}

interface JoinResponse {
  meetingNo: string
  userId: string
  streamId: string
  role: 'owner' | 'member'
  name: string
}

interface ScreenRegistration {
  meetingNo: string
  streamId: string
}

/** One participant stream recorded during a meeting (Live777 DASH output) */
interface RecordingInfo {
  streamId: string
  kind?: 'audio' | 'video'
  minutes?: boolean
  transcriptionOnly?: boolean
  userId: string
  name: string
  /** Live777 storage path prefix holding manifest.mpd and the segments */
  recordDir: string
  startedAt: number
  durationSecs?: number
}

interface MeetingRecord {
  meetingNo: string
  roomId: string
  startedAt: number
  durationSecs: number
  maxConcurrent: number
  participants: Participant[]
  messages: Message[]
  captions: Caption[]
  recordings: RecordingInfo[]
  transcriptionAudioDeletedAt?: number | null
  /** cached LLM artifacts; empty string = not generated yet */
  minutes: string
  polishedTranscript: string
  audioTranscript: string
  transcriptRevision?: number
  audioTranscriptSegments?: {
    userId: string
    name: string
    startMs: number
    endMs: number
    text: string
  }[]
  audioTranscriptionStatus:
    | 'idle'
    | 'processing'
    | 'completed'
    | 'failed'
    | 'interrupted'
  audioTranscriptionError: string
}

interface Message {
  id: string
  userId: string
  name: string
  content: string
  ts: number
}

/** Caption segment injected by the caption bot; same id revises in place */
interface Caption {
  id: string
  userId: string
  name: string
  text: string
  translations: Record<string, string>
  translationTs?: Record<string, number>
  startedAtMs?: number
  isFinal: boolean
  ts: number
}

/**
 * @see https://developer.mozilla.org/en-US/docs/Web/API/RTCPeerConnection/connectionState#value
 */
enum StreamState {
  New = 'new',
  Signaled = 'signaled',
  Connecting = 'connecting',
  Connected = 'connected',
  Disconnected = 'disconnected',
  Failed = 'failed',
  Closed = 'closed',
}

interface Stream {
  userId?: string
  name: string
  avatar?: string
  state: StreamState
  /** 0 while off; on time in ms while on (server-stamped for remote
   * presence, locally set for the own stream) */
  audioStartedAt: number
  videoStartedAt: number
  /** local device state only — an active share is expressed via
   * screenStartedAt on the wire */
  screen?: boolean
  /** 0 while not sharing; server-stamped share start (ms) while sharing */
  screenStartedAt: number
}

interface AuthConfig {
  required: boolean
}

interface OidcTokenResponse {
  token: string
  userId: string
  streamId: string
  name: string
  expiresIn: number
}

interface User {
  streamId: string
  token: string
}

/** Snapshot pushed over SSE, same shape for the initial event and updates */
interface RoomSnapshot {
  ai?: AiSelection
  aiVersion?: number
  type: 'snapshot'
  revision: number
  meetingNo: string | null
  streams: Record<string, Stream>
  presenter: string
  locked: boolean
  participants: Participant[]
  messages: Message[]
  muteAllAt: number
  recordingAt: number | null
  audioRecordingAt?: number | null
  minutesRecordingAt?: number | null
}

interface RoomMessageEvent {
  type: 'message'
  revision: number
  message: Message
}

interface RoomCaptionEvent {
  type: 'caption'
  revision: number
  caption: Caption
}

type RoomEvent = RoomSnapshot | RoomMessageEvent | RoomCaptionEvent

class ApiError extends Error {
  status: number

  constructor(status: number, message: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }
}

let token = ''

function setApiToken(str: string) {
  token = str
}

function authHeaders(): HeadersInit {
  return {
    Authorization: `Bearer ${token}`,
    'Content-Type': 'application/json',
  }
}

async function getAuthConfig(): Promise<AuthConfig> {
  const res = await fetch('/auth/config', { cache: 'no-store' })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function getOidcToken(): Promise<OidcTokenResponse> {
  const res = await fetch('/auth/token', { cache: 'no-store' })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function logoutOidc(): Promise<void> {
  const res = await fetch('/auth/logout', { method: 'POST' })
  if (!res.ok && res.status !== 204) {
    throw new ApiError(res.status, await res.text())
  }
}

async function newUser(): Promise<User> {
  return (
    await fetch('/user/', {
      method: 'POST',
    })
  ).json()
}

async function newRoom(ai = defaultAiSelection()): Promise<Room> {
  const res = await fetch('/room/', {
    headers: authHeaders(),
    method: 'POST',
    body: JSON.stringify({ ai }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

export async function getAiModels(admin = false): Promise<AiCatalog> {
  const res = await fetch(admin ? '/api/admin/ai/models' : '/ai/models', {
    headers: admin ? adminHeaders() : authHeaders(),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

export async function setMeetingAi(
  id: string,
  meetingNo: string,
  version: number,
  ai: AiSelection
): Promise<void> {
  const res = await fetch(`/room/${id}/ai`, {
    headers: authHeaders(),
    method: 'PATCH',
    body: JSON.stringify({ meetingNo, version, ai }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function getRoom(id: string): Promise<RoomDetail> {
  const res = await fetch(`/room/${id}`, {
    headers: authHeaders(),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function patchRoom(
  id: string,
  data: Partial<
    Pick<Room, 'topic' | 'locked' | 'presenter'> & { password: string }
  >
): Promise<Room> {
  const res = await fetch(`/room/${id}`, {
    headers: authHeaders(),
    method: 'PATCH',
    body: JSON.stringify(data),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function joinMeeting(
  id: string,
  name: string,
  password?: string
): Promise<JoinResponse> {
  const res = await fetch(`/room/${id}/join`, {
    headers: authHeaders(),
    method: 'POST',
    body: JSON.stringify({ name, password }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function registerScreen(
  id: string,
  streamId: string
): Promise<ScreenRegistration> {
  const res = await fetch(`/room/${id}/screen`, {
    headers: authHeaders(),
    method: 'POST',
    body: JSON.stringify({ streamId }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function leaveMeeting(id: string, streamId?: string): Promise<void> {
  const res = await fetch(`/room/${id}/leave`, {
    headers: authHeaders(),
    method: 'POST',
    body: streamId ? JSON.stringify({ streamId }) : undefined,
    keepalive: true,
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

/** keepalive variant for page-unload cleanup */
function leaveMeetingKeepalive(id: string, streamId?: string) {
  void fetch(`/room/${id}/leave`, {
    headers: authHeaders(),
    method: 'POST',
    body: streamId ? JSON.stringify({ streamId }) : undefined,
    keepalive: true,
  }).catch(() => {})
}

async function endMeeting(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/end`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function muteAll(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/mute`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function kickParticipant(id: string, userId: string): Promise<void> {
  const res = await fetch(`/room/${id}/participant/${userId}`, {
    headers: authHeaders(),
    method: 'DELETE',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function setPresence(
  id: string,
  status: Stream,
  streamId?: string
): Promise<boolean> {
  try {
    const res = await fetch(`/room/${id}/presence`, {
      headers: authHeaders(),
      method: 'PATCH',
      body: JSON.stringify({
        name: status.name,
        avatar: status.avatar,
        state: status.state,
        // clients report plain states; the server stamps the on times
        audio: status.audioStartedAt > 0,
        video: status.videoStartedAt > 0,
        ...(streamId ? { streamId } : {}),
      }),
    })
    if (!res.ok) console.warn('presence rejected:', res.status)
    return res.ok
  } catch (e) {
    console.warn('presence request failed:', e)
    return false
  }
}

async function setAsrKeywords(
  id: string,
  meetingNo: string,
  keywords: string[]
): Promise<void> {
  const res = await fetch(`/room/${id}/asr-keywords`, {
    headers: authHeaders(),
    method: 'PATCH',
    body: JSON.stringify({ meetingNo, keywords }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function setCaptionTranslation(
  id: string,
  enabled: boolean,
  language: string
): Promise<boolean> {
  try {
    const res = await fetch(`/room/${id}/caption-translation`, {
      headers: authHeaders(),
      method: 'PATCH',
      body: JSON.stringify({ enabled, language }),
    })
    if (!res.ok)
      console.warn('caption translation preference rejected:', res.status)
    return res.ok
  } catch (e) {
    console.warn('caption translation preference request failed:', e)
    return false
  }
}

async function getMyRecords(): Promise<MeetingRecord[]> {
  return (
    await fetch('/user/records', {
      headers: authHeaders(),
    })
  ).json()
}

async function getRoomRecords(id: string): Promise<MeetingRecord[]> {
  const res = await fetch(`/room/${id}/records`, {
    headers: authHeaders(),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

/**
 * Shared POST for the cached record-artifact endpoints. An empty modelId means
 * "server default": it is omitted so a cached artifact remains eligible —
 * only an explicit configured model id forces regeneration.
 */
async function postArtifact<T>(
  path: string,
  headers: HeadersInit,
  force: boolean,
  modelId?: string
): Promise<T> {
  const params = new URLSearchParams()
  if (force) params.set('force', 'true')
  if (modelId) params.set('modelId', modelId)
  const query = params.toString()
  const res = await fetch(query ? `${path}?${query}` : path, {
    headers,
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function createMinutes(
  id: string,
  meetingNo: string,
  force = false,
  model?: string
): Promise<{ minutes?: string; cached?: boolean; status?: string }> {
  return postArtifact(
    `/room/${id}/records/${meetingNo}/minutes`,
    authHeaders(),
    force,
    model
  )
}

async function createCleanup(
  id: string,
  meetingNo: string,
  force = false,
  model?: string
): Promise<{ polishedTranscript?: string; cached?: boolean; status?: string }> {
  return postArtifact(
    `/room/${id}/records/${meetingNo}/cleanup`,
    authHeaders(),
    force,
    model
  )
}

async function startAudioTranscription(
  id: string,
  meetingNo: string,
  force = false,
  model?: string
): Promise<{
  status: MeetingRecord['audioTranscriptionStatus']
  audioTranscript?: string
  cached?: boolean
}> {
  return postArtifact(
    `/room/${id}/records/${meetingNo}/transcription`,
    authHeaders(),
    force,
    model
  )
}

async function sendMessage(id: string, content: string): Promise<Message> {
  const res = await fetch(`/room/${id}/message`, {
    headers: authHeaders(),
    method: 'POST',
    body: JSON.stringify({ content }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function openRoomEvents(id: string): Promise<EventSource> {
  const res = await fetch(`/room/${id}/events/ticket`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  const { ticket } = (await res.json()) as { ticket: string; expiresAt: number }
  return new EventSource(
    `/room/${id}/events?ticket=${encodeURIComponent(ticket)}`
  )
}

// ---------- admin console ----------

interface AdminRecordSummary {
  meetingNo: string
  roomId: string
  /** current topic of the room; null when the room no longer exists */
  roomTopic: string | null
  startedAt: number
  durationSecs: number
  maxConcurrent: number
  participantCount: number
  messageCount: number
  captionCount: number
  recordingCount: number
  hasMinutes: boolean
  hasPolishedTranscript: boolean
}

// sessionStorage: survives a page refresh, dies with the tab. The admin
// console never touches the regular user token in localStorage.
const ADMIN_TOKEN_KEY = 'woom-admin-token'

let adminToken = sessionStorage.getItem(ADMIN_TOKEN_KEY) ?? ''

function setAdminToken(str: string) {
  adminToken = str
  if (str) sessionStorage.setItem(ADMIN_TOKEN_KEY, str)
  else sessionStorage.removeItem(ADMIN_TOKEN_KEY)
}

function adminHeaders(): HeadersInit {
  return {
    Authorization: `Bearer ${adminToken}`,
    'Content-Type': 'application/json',
  }
}

async function adminLogin(
  username: string,
  password: string
): Promise<{ token: string; expiresAt: number }> {
  const res = await fetch('/api/admin/login', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ username, password }),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function getAdminRecords(): Promise<AdminRecordSummary[]> {
  const res = await fetch('/api/admin/records', {
    headers: adminHeaders(),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function getAdminRecord(meetingNo: string): Promise<MeetingRecord> {
  const res = await fetch(`/api/admin/records/${meetingNo}`, {
    headers: adminHeaders(),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function deleteAdminRecord(meetingNo: string): Promise<void> {
  const res = await fetch(`/api/admin/records/${meetingNo}`, {
    headers: adminHeaders(),
    method: 'DELETE',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function createAdminMinutes(
  meetingNo: string,
  force = false,
  model?: string
): Promise<{ minutes?: string; cached?: boolean; status?: string }> {
  return postArtifact(
    `/api/admin/records/${meetingNo}/minutes`,
    adminHeaders(),
    force,
    model
  )
}

async function createAdminCleanup(
  meetingNo: string,
  force = false,
  model?: string
): Promise<{ polishedTranscript?: string; cached?: boolean; status?: string }> {
  return postArtifact(
    `/api/admin/records/${meetingNo}/cleanup`,
    adminHeaders(),
    force,
    model
  )
}

// ---------- recording & playback ----------

async function startRecording(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/recording`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function stopRecording(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/recording`, {
    headers: authHeaders(),
    method: 'DELETE',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function startAudioRecording(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/recording/audio`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function stopAudioRecording(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/recording/audio`, {
    headers: authHeaders(),
    method: 'DELETE',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function startMinutesRecording(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/recording/minutes`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

async function stopMinutesRecording(id: string): Promise<void> {
  const res = await fetch(`/room/${id}/recording/minutes`, {
    headers: authHeaders(),
    method: 'DELETE',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

interface PlaybackTicket {
  ticket: string
  expiresAt: number
}

async function createPlaybackTicket(
  id: string,
  meetingNo: string
): Promise<PlaybackTicket> {
  const res = await fetch(`/room/${id}/records/${meetingNo}/playback/ticket`, {
    headers: authHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

async function createAdminPlaybackTicket(
  meetingNo: string
): Promise<PlaybackTicket> {
  const res = await fetch(`/api/admin/records/${meetingNo}/playback/ticket`, {
    headers: adminHeaders(),
    method: 'POST',
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}

/** DASH manifest URL for a recording; the ticket authorizes media GETs */
function playbackUrl(
  id: string,
  meetingNo: string,
  recordDir: string,
  ticket: string
): string {
  return `/room/${id}/records/${meetingNo}/playback/${recordDir}/manifest.mpd?ticket=${encodeURIComponent(ticket)}`
}

function adminPlaybackUrl(
  meetingNo: string,
  recordDir: string,
  ticket: string
): string {
  return `/api/admin/records/${meetingNo}/playback/${recordDir}/manifest.mpd?ticket=${encodeURIComponent(ticket)}`
}

async function createRecordingPlaybackUrl(
  roomId: string,
  meetingNo: string,
  recordDir: string,
  admin = false
): Promise<string> {
  if (admin) {
    const { ticket } = await createAdminPlaybackTicket(meetingNo)
    return adminPlaybackUrl(meetingNo, recordDir, ticket)
  }
  const { ticket } = await createPlaybackTicket(roomId, meetingNo)
  return playbackUrl(roomId, meetingNo, recordDir, ticket)
}

async function deleteAdminRecording(
  meetingNo: string,
  recordDir: string
): Promise<void> {
  const res = await fetch(
    `/api/admin/records/${meetingNo}/recordings/${recordDir}`,
    {
      headers: adminHeaders(),
      method: 'DELETE',
    }
  )
  if (!res.ok) throw new ApiError(res.status, await res.text())
}

export type {
  AdminRecordSummary,
  AuthConfig,
  Caption,
  JoinResponse,
  Meeting,
  MeetingRecord,
  Message,
  OidcTokenResponse,
  Participant,
  PlaybackTicket,
  RecordingInfo,
  Room,
  RoomDetail,
  RoomEvent,
  RoomSnapshot,
  ScreenRegistration,
  Stream,
}
export {
  ApiError,
  adminLogin,
  adminToken,
  createAdminCleanup,
  createAdminMinutes,
  createCleanup,
  createMinutes,
  createRecordingPlaybackUrl,
  deleteAdminRecord,
  deleteAdminRecording,
  endMeeting,
  getAdminRecord,
  getAdminRecords,
  getAuthConfig,
  getMyRecords,
  getOidcToken,
  getRoom,
  getRoomRecords,
  joinMeeting,
  kickParticipant,
  leaveMeeting,
  leaveMeetingKeepalive,
  logoutOidc,
  muteAll,
  newRoom,
  newUser,
  openRoomEvents,
  patchRoom,
  registerScreen,
  StreamState,
  sendMessage,
  setAdminToken,
  setApiToken,
  setAsrKeywords,
  setCaptionTranslation,
  setPresence,
  startAudioRecording,
  startAudioTranscription,
  startMinutesRecording,
  startRecording,
  stopAudioRecording,
  stopMinutesRecording,
  stopRecording,
  token,
}

export interface UsageTotals {
  traffic: {
    ingressBytes: string
    egressBytes: string
    totalBytes: string
  }
  tokens: {
    input: string
    output: string
    total: string
    cachedInput: string
    uncachedInput: string
  }
  realtimeCaptions: {
    activeMs: string
    sessions: number
    activeSessions: number
  }
  asr: {
    processedAudioMs: string
    submittedAudioMs: string
  }
}
export interface UsageParticipant extends UsageTotals {
  participantId: string
}
export interface UsageReport extends UsageTotals {
  meetingNo: string
  participants: UsageParticipant[]
  attempts: {
    id: string
    feature: string
    provider: string
    model: string
    status: string
    completeness: string
  }[]
  recordCount: number
  incompleteRecords: number
  observedAtMs: number
  /** True when the bounded journal read dropped records; totals are partial. */
  recordsTruncated: boolean
  /** `reason` is absent only when the last collection succeeded. */
  sources: Record<
    string,
    { available: boolean; checkedAtMs: number; reason?: string }
  >
}
export async function getMeetingUsage(
  roomId: string,
  meetingNo: string,
  admin = false
): Promise<UsageReport> {
  const url = admin
    ? `/api/admin/records/${encodeURIComponent(meetingNo)}/usage`
    : `/room/${encodeURIComponent(roomId)}/meetings/${encodeURIComponent(meetingNo)}/usage`
  const res = await fetch(url, {
    headers: admin ? adminHeaders() : authHeaders(),
  })
  if (!res.ok) throw new ApiError(res.status, await res.text())
  return res.json()
}
