<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import {
  type AiSelection,
  ApiError,
  createCleanup,
  createMinutes,
  createPlaybackTicket,
  getRoom,
  getRoomRecords,
  type MeetingRecord,
  playbackUrl,
  type RecordingInfo,
  setApiToken,
  startAudioTranscription,
} from '../lib/api'
import { ensureAuth, isAuthRedirectError, loadAuthConfig } from '../lib/auth'
import {
  errorText,
  formatDate,
  formatDuration as localizedDuration,
  t,
} from '../lib/i18n'
import { getStorage } from '../lib/storage'
import MeetingUsage from './meeting-usage.vue'
import DashPlayer from './player/dash-player.vue'
import RecordAiOptions from './record-ai-options.vue'
import SvgChevron from './svg/chevron.vue'
import Loading from './svg/loading.vue'

const RECENT_LIMIT = 5

const props = defineProps<{ roomId: string }>()

/** transient per-artifact state; generated content lives on the record itself */
interface ArtifactState {
  loading: boolean
  hint: '' | 'disabled' | 'no-transcript'
  error: unknown
}

const recordModels = ref<Record<string, AiSelection>>({})
const records = ref<MeetingRecord[]>([])
const showAll = ref(false)
const expanded = ref('')
const minutesStates = ref<Record<string, ArtifactState>>({})
const cleanupStates = ref<Record<string, ArtifactState>>({})
const transcriptionErrors = ref<Record<string, unknown>>({})
const disposed = ref(false)

const visibleRecords = computed(() =>
  showAll.value ? records.value : records.value.slice(0, RECENT_LIMIT)
)

const emptyArtifact = (): ArtifactState => ({
  loading: false,
  hint: '',
  error: '',
})

const minutesState = (meetingNo: string): ArtifactState =>
  minutesStates.value[meetingNo] ?? emptyArtifact()
const cleanupState = (meetingNo: string): ArtifactState =>
  cleanupStates.value[meetingNo] ?? emptyArtifact()

// One record at a time, like the admin record list: keeps the per-record AI
// and usage panels ambiguous-free (their test ids and state are per meeting).
const toggleExpand = (meetingNo: string) => {
  expanded.value = expanded.value === meetingNo ? '' : meetingNo
}

const generate = async (kind: 'minutes' | 'cleanup', record: MeetingRecord) => {
  const map = kind === 'minutes' ? minutesStates.value : cleanupStates.value
  if (!map[record.meetingNo]) map[record.meetingNo] = emptyArtifact()
  const state = map[record.meetingNo]
  if (state.loading) return
  state.loading = true
  state.hint = ''
  state.error = ''
  // a non-empty artifact is the cached value: regenerating forces it
  const force =
    kind === 'minutes' ? !!record.minutes : !!record.polishedTranscript
  try {
    if (kind === 'minutes') {
      const res = await createMinutes(
        props.roomId,
        record.meetingNo,
        force,
        recordModels.value[record.meetingNo]?.[kind]
      )
      if (res.status === 'processing') {
        await waitForArtifact(kind, record, record.minutes, force)
      } else if (res.minutes !== undefined) {
        record.minutes = res.minutes
      }
    } else {
      const res = await createCleanup(
        props.roomId,
        record.meetingNo,
        force,
        recordModels.value[record.meetingNo]?.[kind]
      )
      if (res.status === 'processing') {
        await waitForArtifact(kind, record, record.polishedTranscript, force)
      } else if (res.polishedTranscript !== undefined) {
        record.polishedTranscript = res.polishedTranscript
      }
    }
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) {
      state.hint = 'disabled'
    } else if (e instanceof ApiError && e.status === 400) {
      state.hint = 'no-transcript'
    } else {
      state.error = e
    }
  } finally {
    state.loading = false
  }
}

const waitForArtifact = async (
  kind: 'minutes' | 'cleanup',
  record: MeetingRecord,
  previous: string,
  force: boolean
) => {
  for (let attempt = 0; attempt < 40 && !disposed.value; attempt += 1) {
    await new Promise(resolve => window.setTimeout(resolve, 750))
    const latest = await getRoomRecords(props.roomId)
    const current = latest.find(item => item.meetingNo === record.meetingNo)
    if (!current) return
    const value =
      kind === 'minutes' ? current.minutes : current.polishedTranscript
    if (value && (!force || value !== previous)) {
      if (kind === 'minutes') record.minutes = value
      else record.polishedTranscript = value
      return
    }
  }
  throw new Error('artifact generation timed out')
}

const generateMinutes = (record: MeetingRecord) => generate('minutes', record)
const polishTranscript = (record: MeetingRecord) => generate('cleanup', record)

const CLEANUP_POLL_LIMIT = 20

const hasTemporaryAudio = (record: MeetingRecord) =>
  record.recordings.some(recording => recording.transcriptionOnly)

const transcriptionPending = (record: MeetingRecord) =>
  record.audioTranscriptionStatus === 'processing' ||
  (record.audioTranscriptionStatus === 'idle' &&
    record.recordings.some(recording => recording.minutes))

const needsTranscriptionPoll = (record: MeetingRecord) =>
  transcriptionPending(record) ||
  (record.audioTranscriptionStatus === 'completed' && hasTemporaryAudio(record))

const pollTranscription = async (record: MeetingRecord) => {
  let cleanupPolls = 0
  while (
    !disposed.value &&
    (transcriptionPending(record) ||
      (record.audioTranscriptionStatus === 'completed' &&
        hasTemporaryAudio(record) &&
        cleanupPolls < CLEANUP_POLL_LIMIT))
  ) {
    const waitingCleanup =
      !transcriptionPending(record) &&
      record.audioTranscriptionStatus === 'completed'
    if (waitingCleanup) cleanupPolls += 1
    await new Promise(resolve =>
      window.setTimeout(resolve, waitingCleanup ? 300 : 1500)
    )
    if (disposed.value) return
    try {
      const latest = await getRoomRecords(props.roomId)
      const current = latest.find(item => item.meetingNo === record.meetingNo)
      if (!current) return
      record.audioTranscript = current.audioTranscript
      record.recordings = current.recordings
      record.transcriptionAudioDeletedAt = current.transcriptionAudioDeletedAt
      record.transcriptRevision = current.transcriptRevision
      record.minutes = current.minutes
      record.polishedTranscript = current.polishedTranscript
      record.audioTranscriptionStatus = current.audioTranscriptionStatus
      record.audioTranscriptionError = current.audioTranscriptionError
    } catch {
      // A temporary network failure is retried on the next poll.
    }
  }
}

const canTranscribe = (record: MeetingRecord) =>
  record.recordings.length > 0 && !record.transcriptionAudioDeletedAt

const transcribeAudio = async (record: MeetingRecord) => {
  transcriptionErrors.value[record.meetingNo] = ''
  try {
    const result = await startAudioTranscription(
      props.roomId,
      record.meetingNo,
      !!record.audioTranscript,
      recordModels.value[record.meetingNo]?.transcription
    )
    record.audioTranscriptionStatus = result.status
    record.audioTranscriptionError = ''
    if (result.audioTranscript) record.audioTranscript = result.audioTranscript
    if (needsTranscriptionPoll(record)) {
      await pollTranscription(record)
    }
  } catch (error) {
    if (error instanceof ApiError && error.status === 404) {
      transcriptionErrors.value[record.meetingNo] = 'disabled'
    } else {
      transcriptionErrors.value[record.meetingNo] = error
    }
  }
}

/** at most one recording plays at a time, keyed by meetingNo + recordDir */
const playbackKey = ref('')
const playbackSrc = ref('')
const playbackAudioOnly = ref(false)
const playbackLoading = ref('')
const playbackError = ref<unknown>('')

const playRecording = async (
  record: MeetingRecord,
  recording: RecordingInfo
) => {
  const key = `${record.meetingNo}:${recording.recordDir}`
  if (playbackKey.value === key) {
    playbackKey.value = ''
    playbackSrc.value = ''
    return
  }
  if (playbackLoading.value) return
  playbackLoading.value = key
  playbackError.value = ''
  try {
    const ticket = await createPlaybackTicket(props.roomId, record.meetingNo)
    playbackSrc.value = playbackUrl(
      props.roomId,
      record.meetingNo,
      recording.recordDir,
      ticket.ticket
    )
    playbackAudioOnly.value = recording.kind === 'audio'
    playbackKey.value = key
  } catch (e) {
    playbackError.value = e
  } finally {
    playbackLoading.value = ''
  }
}

const formatStart = (secs: number) => formatDate(secs)

const formatDuration = (record: MeetingRecord) =>
  localizedDuration(record.endedAt - record.startedAt)

onMounted(async () => {
  // owner-only and room-scoped: nothing is fetched on the bare welcome page
  // or for visitors who cannot own this room
  const oidcRequired = await loadAuthConfig().then(
    cfg => cfg.required,
    () => false
  )
  if (oidcRequired) {
    try {
      await ensureAuth(`${window.location.pathname}${window.location.search}`)
    } catch (error) {
      if (isAuthRedirectError(error)) return
      return
    }
  } else {
    const stored = getStorage()
    if (!stored.token || !stored.stream) return
    setApiToken(stored.token)
  }
  const user = getStorage()
  if (!user.token || !user.stream) return
  try {
    const detail = await getRoom(props.roomId)
    if (detail.owner !== user.stream) return
    const list = await getRoomRecords(props.roomId)
    records.value = list.sort((a, b) => b.startedAt - a.startedAt)
    for (const record of records.value) {
      if (needsTranscriptionPoll(record)) {
        void pollTranscription(record)
      }
    }
  } catch {
    // room gone or records unavailable: keep the section hidden
  }
})

onUnmounted(() => {
  disposed.value = true
})
</script>

<template>
  <section v-if="records.length" class="panel w-full max-w-2xl p-6 sm:p-8 flex flex-col gap-4" data-testid="records-section">
    <h2 class="text-lg font-semibold text-heading">{{ t('meeting_history') }}</h2>

    <ul class="flex flex-col gap-2">
      <li
        v-for="record in visibleRecords"
        :key="record.meetingNo"
        class="rounded-2xl bg-control ring-1 ring-line px-4 py-3"
        data-testid="record-item"
      >
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div class="min-w-0">
            <p class="text-sm font-medium text-foreground">{{ formatStart(record.startedAt) }}</p>
            <p class="mt-0.5 text-xs text-muted">
              {{ formatDuration(record) }} · {{ t('record_summary', { participants: record.participants.length, messages: record.messages.length, captions: record.captions.length }) }}
            </p>
          </div>
          <button
            class="icon-btn w-9 h-9 shrink-0"
            :aria-expanded="expanded === record.meetingNo"
            :aria-label="t('toggle_transcript')"
            data-testid="record-expand"
            @click="toggleExpand(record.meetingNo)"
          >
            <SvgChevron class="h-4 w-4 transition-transform" :class="{ 'rotate-180': expanded === record.meetingNo }" />
          </button>
        </div>

        <div v-if="expanded === record.meetingNo" class="mt-3 flex flex-col gap-3 border-t border-line pt-3">
          <MeetingUsage :room-id="roomId" :meeting-no="record.meetingNo" />
          <div class="rounded-xl bg-surface px-3 py-2 text-sm flex flex-col gap-1" data-testid="record-transcript">
            <template v-if="record.captions.length">
              <p v-for="caption in record.captions" :key="caption.id" class="text-foreground break-words whitespace-pre-wrap">{{ caption.name }}: {{ caption.text }}</p>
            </template>
            <p v-else class="text-muted">{{ t('no_transcript') }}</p>
          </div>

          <div v-if="record.recordings.length" class="flex flex-col gap-2" data-testid="record-recordings">
            <p class="text-xs font-medium text-muted">{{ t('recordings') }}</p>
            <div
              v-for="recording in record.recordings"
              :key="recording.recordDir"
              class="flex items-center gap-2 text-sm"
              data-testid="record-recording"
            >
              <span class="text-foreground">{{ recording.name || t('unknown') }}</span>
              <span class="text-xs text-muted" data-testid="record-recording-kind">{{ recording.transcriptionOnly ? t('minutes_audio_temporary') : recording.kind === 'audio' ? t('audio_recording') : t('video_recording') }}</span>
              <span class="text-xs text-muted">{{ formatStart(recording.startedAt) }}</span>
              <button
                class="btn-primary px-3 py-1 text-xs ml-auto"
                :disabled="!!playbackLoading"
                data-testid="record-play"
                @click="playRecording(record, recording)"
              >
                {{ playbackKey === `${record.meetingNo}:${recording.recordDir}` ? t('stop') : t('play') }}
              </button>
            </div>
            <p v-if="playbackError" class="text-xs text-danger" data-testid="record-playback-error">{{ errorText(playbackError) }}</p>
            <DashPlayer v-if="playbackSrc" :key="playbackKey" :src="playbackSrc" :audio-only="playbackAudioOnly" />
          </div>

          <p v-if="record.transcriptionAudioDeletedAt" class="text-xs text-muted" data-testid="record-transcription-audio-deleted">{{ t('minutes_audio_deleted') }}</p>
          <RecordAiOptions v-model="recordModels[record.meetingNo]" :transcription="canTranscribe(record)" />
          <div class="flex flex-wrap gap-2">
            <button
              v-if="canTranscribe(record)"
              class="btn-primary px-3 py-1.5 text-sm"
              :disabled="record.audioTranscriptionStatus === 'processing'"
              data-testid="record-audio-transcription"
              @click="transcribeAudio(record)"
            >
              <Loading v-if="record.audioTranscriptionStatus === 'processing'" />
              {{ record.audioTranscript ? t('regenerate_transcription') : t('transcribe_recordings') }}
            </button>
            <button
              class="btn-primary px-3 py-1.5 text-sm"
              :disabled="minutesState(record.meetingNo).loading"
              data-testid="record-minutes"
              @click="generateMinutes(record)"
            >
              <Loading v-if="minutesState(record.meetingNo).loading" />
              {{ record.minutes ? t('regenerate') : t('generate_minutes') }}
            </button>
            <button
              class="btn-primary px-3 py-1.5 text-sm"
              :disabled="cleanupState(record.meetingNo).loading"
              data-testid="record-cleanup"
              @click="polishTranscript(record)"
            >
              <Loading v-if="cleanupState(record.meetingNo).loading" />
              {{ record.polishedTranscript ? t('regenerate') : t('polish_transcript') }}
            </button>
          </div>

          <p v-if="transcriptionErrors[record.meetingNo] === 'disabled'" class="text-xs text-muted" data-testid="record-transcription-disabled">
            {{ t('transcription_disabled') }}
          </p>
          <p v-else-if="transcriptionErrors[record.meetingNo]" class="text-xs text-danger" data-testid="record-transcription-error">
            {{ errorText(transcriptionErrors[record.meetingNo]) }}
          </p>
          <p v-if="record.audioTranscriptionError" class="text-xs text-danger" data-testid="record-transcription-error">
            {{ record.audioTranscriptionError }}
          </p>
          <div v-if="record.audioTranscript">
            <p class="mb-1 text-xs font-medium text-muted">{{ t('audio_transcript') }}</p>
            <p class="rounded-xl bg-surface px-3 py-2 text-sm text-foreground break-words whitespace-pre-wrap" data-testid="record-audio-transcript">
              {{ record.audioTranscript }}
            </p>
          </div>

          <p v-if="minutesState(record.meetingNo).hint === 'disabled'" class="text-xs text-muted" data-testid="minutes-hint">
            {{ t('minutes_disabled') }}
          </p>
          <p v-else-if="minutesState(record.meetingNo).hint === 'no-transcript'" class="text-xs text-muted" data-testid="minutes-hint">
            {{ t('minutes_no_transcript') }}
          </p>
          <p v-if="minutesState(record.meetingNo).error" class="text-xs text-danger" data-testid="minutes-error">
            {{ errorText(minutesState(record.meetingNo).error) }}
          </p>
          <p v-if="record.minutes" class="rounded-xl bg-surface px-3 py-2 text-sm text-foreground break-words whitespace-pre-wrap" data-testid="minutes-content">
            {{ record.minutes }}
          </p>

          <p v-if="cleanupState(record.meetingNo).hint === 'disabled'" class="text-xs text-muted" data-testid="cleanup-hint">
            {{ t('cleanup_disabled') }}
          </p>
          <p v-else-if="cleanupState(record.meetingNo).hint === 'no-transcript'" class="text-xs text-muted" data-testid="cleanup-hint">
            {{ t('cleanup_no_transcript') }}
          </p>
          <p v-if="cleanupState(record.meetingNo).error" class="text-xs text-danger" data-testid="cleanup-error">
            {{ errorText(cleanupState(record.meetingNo).error) }}
          </p>
          <div v-if="record.polishedTranscript">
            <p class="mb-1 text-xs font-medium text-muted">{{ t('polished_transcript') }}</p>
            <p class="rounded-xl bg-surface px-3 py-2 text-sm text-foreground break-words whitespace-pre-wrap" data-testid="cleanup-content">
              {{ record.polishedTranscript }}
            </p>
          </div>
        </div>
      </li>
    </ul>

    <button
      v-if="!showAll && records.length > RECENT_LIMIT"
      class="self-center text-sm text-accent underline underline-offset-2 cursor-pointer"
      data-testid="records-show-all"
      @click="showAll = true"
    >
      {{ t('show_all_meetings', { count: records.length }) }}
    </button>
  </section>
</template>
