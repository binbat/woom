import { ref } from 'vue'
import {
  defaultAiSelection,
  type Participant,
  type StreamState,
} from '../lib/api'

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
  /** local device state only; server presence carries screenStartedAt */
  screen?: boolean
  /** server-stamped start time (ms) of an active screen share */
  screenStartedAt?: number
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

const deviceSpeaker = ref<string>('')
const speakerStatus = ref<boolean>(true)

/** live room flags from the SSE snapshot (presenter/lock can change anytime) */
const roomInfo = ref<{ owner: string; presenter: string; locked: boolean }>({
  owner: '',
  presenter: '',
  locked: false,
})
const roomParticipants = ref<Participant[]>([])

export type { UserStatus }
export {
  adminMode,
  audioRecordingAt,
  deviceSpeaker,
  joinedMeetingNo,
  joinPassword,
  localStreamId,
  meetingAi,
  meetingAiVersion,
  meetingId,
  meetingJoined,
  minutesRecordingAt,
  pendingCreateRecording,
  recordingAt,
  recordsRoomId,
  roomInfo,
  roomParticipants,
  speakerStatus,
}
