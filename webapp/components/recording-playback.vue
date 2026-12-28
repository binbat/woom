<script setup lang="ts">
import { onUnmounted, ref, watch } from 'vue'
import {
  ApiError,
  createRecordingPlaybackUrl,
  type RecordingInfo,
} from '../lib/api'
import { errorText, formatDate, t } from '../lib/i18n'
import DashPlayer from './player/dash-player.vue'

const props = defineProps<{
  roomId: string
  meetingNo: string
  recordings: RecordingInfo[]
  admin?: boolean
}>()
const emit = defineEmits<(e: 'auth-expired') => void>()

const playbackKey = ref('')
const playbackSrc = ref('')
const playbackAudioOnly = ref(false)
const playbackLoading = ref('')
const playbackError = ref<unknown>('')
let generation = 0

const keyFor = (recording: RecordingInfo) =>
  `${props.meetingNo}:${recording.recordDir}`

const closePlayback = () => {
  generation += 1
  playbackKey.value = ''
  playbackSrc.value = ''
  playbackAudioOnly.value = false
  playbackLoading.value = ''
}

const playRecording = async (recording: RecordingInfo) => {
  const key = keyFor(recording)
  if (playbackKey.value === key) {
    closePlayback()
    return
  }
  if (playbackLoading.value) return
  const version = ++generation
  playbackKey.value = ''
  playbackSrc.value = ''
  playbackLoading.value = key
  playbackError.value = ''
  try {
    const src = await createRecordingPlaybackUrl(
      props.roomId,
      props.meetingNo,
      recording.recordDir,
      props.admin
    )
    if (version !== generation) return
    playbackSrc.value = src
    playbackAudioOnly.value = recording.kind === 'audio'
    playbackKey.value = key
  } catch (error) {
    if (version !== generation) return
    if (props.admin && error instanceof ApiError && error.status === 401) {
      emit('auth-expired')
    } else {
      playbackError.value = error
    }
  } finally {
    if (version === generation) playbackLoading.value = ''
  }
}

watch(() => props.meetingNo, closePlayback)
watch(
  () => props.recordings,
  recordings => {
    if (
      playbackKey.value &&
      !recordings.some(recording => keyFor(recording) === playbackKey.value)
    ) {
      closePlayback()
    }
  }
)
onUnmounted(() => {
  generation += 1
})
</script>

<template>
  <div
    class="flex flex-col gap-2"
    :data-testid="admin ? 'admin-recordings' : 'record-recordings'"
  >
    <p v-if="!admin" class="text-xs font-medium text-muted">{{ t('recordings') }}</p>
    <div
      v-for="recording in recordings"
      :key="recording.recordDir"
      class="flex flex-wrap items-center gap-2 text-sm"
      :data-testid="admin ? 'admin-recording-item' : 'record-recording'"
    >
      <span class="text-foreground">{{ recording.name || t('unknown') }}</span>
      <span class="text-xs text-muted" :data-testid="admin ? 'admin-recording-kind' : 'record-recording-kind'">{{ recording.transcriptionOnly ? t('minutes_audio_temporary') : recording.kind === 'audio' ? t('audio_recording') : t('video_recording') }}</span>
      <span v-if="admin" class="text-xs text-muted font-mono">{{ recording.userId.slice(0, 8) }}</span>
      <span class="text-xs text-muted">{{ formatDate(recording.startedAt) }}</span>
      <span class="ml-auto flex gap-2">
        <button
          class="btn-primary px-3 py-1 text-xs"
          :disabled="!!playbackLoading"
          :data-testid="admin ? 'admin-recording-play' : 'record-play'"
          @click="playRecording(recording)"
        >
          {{ playbackKey === keyFor(recording) ? t('stop') : t('play') }}
        </button>
        <slot name="actions" :recording="recording" />
      </span>
    </div>
    <p v-if="admin && !recordings.length" class="text-sm text-muted">{{ t('no_recordings') }}</p>
    <p
      v-if="playbackError"
      class="text-xs text-danger"
      :data-testid="admin ? 'admin-playback-error' : 'record-playback-error'"
    >
      {{ errorText(playbackError) }}
    </p>
    <DashPlayer
      v-if="playbackSrc"
      :key="playbackKey"
      :src="playbackSrc"
      :audio-only="playbackAudioOnly"
    />
  </div>
</template>
