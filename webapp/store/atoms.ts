import { computed, ref, shallowRef } from 'vue'
import {
  defaultAiSelection,
  type Participant,
  type StreamState,
} from '../lib/api'

interface UserStream {
  streamId: string
  stream: MediaStream
  name: string
  /** server-stamped share start (secs); undefined means the echo is pending */
  startedAt?: number
}

interface UserStatus {
  userId?: string
  /**
   * nick name
   */
  name: string
  avatar?: string
  state: StreamState
  audio: boolean
  video: boolean
  screen: boolean
}

const meetingAi = ref(defaultAiSelection())
const meetingAiVersion = ref(0)
const meetingId = ref('')
const meetingJoined = ref(false)
const localStreamId = ref('')
const joinedMeetingNo = ref('')
const joinPassword = ref('')
/** true when the app was opened on the /admin console path */
const adminMode = ref(false)
/** room id when viewing the dedicated /{roomId}/records history page */
const recordsRoomId = ref('')
/** recording presets selected at room creation to auto-start on owner join */
const pendingCreateRecording = ref<{
  roomId: string
  minutes: boolean
  audio: boolean
  video: boolean
} | null>(null)
/** non-null while meeting audio/video is being recorded (server snapshot) */
const recordingAt = ref<number | null>(null)
/** non-null while retained meeting audio is being recorded (server snapshot) */
const audioRecordingAt = ref<number | null>(null)
/** non-null while temporary audio is captured for AI minutes */
const minutesRecordingAt = ref<number | null>(null)

// Streams currently sharing their screen register here; the presentation
// slot is derived from the registry instead of players pushing/clearing a
// single global stream, so one sharer stopping can never clear another
// sharer's presentation (https://github.com/binbat/woom/issues/47).
// The stage goes to the share with the newest server-stamped startedAt, so
// every client ranks simultaneous shares identically regardless of arrival
// order. An undefined startedAt (own share before its server echo) counts as
// newest; equal stamps break ties by streamId.
const presentationCandidates = shallowRef(new Map<string, UserStream>())

const registerPresentation = (streamId: string, candidate: UserStream) => {
  const next = new Map(presentationCandidates.value)
  next.set(streamId, candidate)
  presentationCandidates.value = next
}

const unregisterPresentation = (streamId: string) => {
  if (!presentationCandidates.value.has(streamId)) return
  const next = new Map(presentationCandidates.value)
  next.delete(streamId)
  presentationCandidates.value = next
}

const emptyPresentation: UserStream = {
  streamId: '',
  stream: new MediaStream(),
  name: 'Presentation',
}

const startedAtRank = (candidate: UserStream) =>
  candidate.startedAt ?? Number.POSITIVE_INFINITY

const presentationStream = computed<UserStream>(() => {
  let newest: UserStream | undefined
  for (const candidate of presentationCandidates.value.values()) {
    if (
      !newest ||
      startedAtRank(candidate) > startedAtRank(newest) ||
      (startedAtRank(candidate) === startedAtRank(newest) &&
        candidate.streamId > newest.streamId)
    ) {
      newest = candidate
    }
  }
  return newest ?? emptyPresentation
})

const enabledPresentation = computed(
  () => presentationStream.value.stream.getVideoTracks().length !== 0
)

const deviceSpeaker = ref<string>('')
const speakerStatus = ref<boolean>(true)

/** live room flags from the SSE snapshot (presenter/lock can change anytime) */
const roomInfo = ref<{ owner: string; presenter: string; locked: boolean }>({
  owner: '',
  presenter: '',
  locked: false,
})
const roomParticipants = ref<Participant[]>([])

export type { UserStatus, UserStream }
export {
  adminMode,
  audioRecordingAt,
  deviceSpeaker,
  enabledPresentation,
  joinedMeetingNo,
  joinPassword,
  localStreamId,
  meetingAi,
  meetingAiVersion,
  meetingId,
  meetingJoined,
  minutesRecordingAt,
  pendingCreateRecording,
  presentationStream,
  recordingAt,
  recordsRoomId,
  registerPresentation,
  roomInfo,
  roomParticipants,
  speakerStatus,
  unregisterPresentation,
}
