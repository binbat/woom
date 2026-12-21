<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue'
import { t } from '../lib/i18n'
import { deviceSpeaker, speakerStatus } from '../store/atoms'
import SvgAudio from './svg/audio.vue'

const props = defineProps<{
  stream: MediaStream
  audio: boolean
}>()

const RECORDING_SECONDS = 6

type TestState = 'idle' | 'recording' | 'playing' | 'ready'

const state = ref<TestState>('idle')
const secondsLeft = ref(RECORDING_SECONDS)
const recordingUrl = ref('')
const failed = ref(false)
const playback = ref<HTMLAudioElement>()

let recorder: MediaRecorder | undefined
let chunks: Blob[] = []
let recordingTimer: number | undefined
let countdownTimer: number | undefined
let generation = 0

const audioTrack = computed(() =>
  props.audio ? props.stream.getAudioTracks()[0] : undefined
)
const progress = computed(
  () => ((RECORDING_SECONDS - secondsLeft.value) / RECORDING_SECONDS) * 100
)
const status = computed(() => {
  if (!audioTrack.value) return t('mic_test_unavailable')
  if (failed.value) return t('mic_test_failed')
  if (state.value === 'recording')
    return t('mic_test_recording', { seconds: secondsLeft.value })
  if (state.value === 'playing') return t('mic_test_playing')
  if (state.value === 'ready') return t('mic_test_ready')
  return t('mic_test_hint', { seconds: RECORDING_SECONDS })
})

const clearTimers = () => {
  window.clearTimeout(recordingTimer)
  window.clearInterval(countdownTimer)
  recordingTimer = undefined
  countdownTimer = undefined
}

const disposeRecorder = () => {
  const current = recorder
  recorder = undefined
  if (!current) return
  current.ondataavailable = null
  current.onerror = null
  current.onstop = null
  if (current.state !== 'inactive') current.stop()
}

const pausePlayback = () => {
  const element = playback.value
  if (!element) return
  element.pause()
  element.currentTime = 0
}

const reset = () => {
  generation++
  clearTimers()
  disposeRecorder()
  pausePlayback()
  if (recordingUrl.value) URL.revokeObjectURL(recordingUrl.value)
  recordingUrl.value = ''
  chunks = []
  secondsLeft.value = RECORDING_SECONDS
  state.value = 'idle'
  failed.value = false
}

const fail = () => {
  clearTimers()
  disposeRecorder()
  chunks = []
  state.value = 'idle'
  failed.value = true
}

const playRecording = async () => {
  const currentGeneration = generation
  const element = playback.value
  if (!element || !recordingUrl.value) return

  state.value = 'playing'
  element.currentTime = 0
  if (
    element.setSinkId &&
    deviceSpeaker.value &&
    deviceSpeaker.value !== 'none'
  ) {
    await element.setSinkId(deviceSpeaker.value).catch(() => {})
  }
  if (currentGeneration !== generation || !recordingUrl.value) return
  try {
    await element.play()
  } catch {
    if (currentGeneration === generation) state.value = 'ready'
  }
}

const finishRecording = async (currentGeneration: number) => {
  if (currentGeneration !== generation) return
  recorder = undefined
  clearTimers()
  const blob = new Blob(chunks, {
    type: chunks[0]?.type || 'audio/webm',
  })
  chunks = []
  if (!blob.size) {
    fail()
    return
  }

  recordingUrl.value = URL.createObjectURL(blob)
  state.value = 'ready'
  await nextTick()
  if (currentGeneration === generation) void playRecording()
}

const stopRecording = () => {
  clearTimers()
  if (recorder && recorder.state !== 'inactive') recorder.stop()
}

const start = () => {
  const track = audioTrack.value
  if (!track || state.value === 'recording') return

  reset()
  const currentGeneration = generation
  try {
    const current = new MediaRecorder(new MediaStream([track]))
    recorder = current
    current.ondataavailable = event => {
      if (event.data.size) chunks.push(event.data)
    }
    current.onerror = () => {
      if (currentGeneration === generation) fail()
    }
    current.onstop = () => void finishRecording(currentGeneration)
    current.start()
    state.value = 'recording'
    const deadline = Date.now() + RECORDING_SECONDS * 1000
    countdownTimer = window.setInterval(() => {
      secondsLeft.value = Math.max(0, Math.ceil((deadline - Date.now()) / 1000))
    }, 200)
    recordingTimer = window.setTimeout(stopRecording, RECORDING_SECONDS * 1000)
  } catch {
    fail()
  }
}

const stopPlayback = () => {
  generation++
  pausePlayback()
  state.value = 'ready'
}

watch(audioTrack, reset)
watch(deviceSpeaker, device => {
  const element = playback.value
  if (element?.setSinkId && device && device !== 'none') {
    void element.setSinkId(device).catch(() => {})
  }
})
onUnmounted(reset)
</script>

<template>
  <div
    class="panel flex flex-col gap-3 p-4"
    :style="{ width: 'min(360px, 92vw)' }"
    data-testid="mic-test"
    :data-state="state"
  >
    <div class="flex items-center gap-2 text-sm font-medium text-heading">
      <SvgAudio class="h-4 w-4 text-accent" />
      <span>{{ t('mic_test') }}</span>
    </div>
    <p
      class="min-h-5 text-xs leading-5"
      :class="failed ? 'text-danger' : 'text-muted'"
      :role="failed ? 'alert' : undefined"
      data-testid="mic-test-status"
    >{{ status }}</p>
    <div v-if="state === 'recording'" class="h-1.5 overflow-hidden rounded-full bg-control">
      <div class="h-full rounded-full bg-indigo-500 transition-[width] duration-200" :style="{ width: `${progress}%` }" />
    </div>
    <div class="flex justify-end gap-2">
      <button
        v-if="state === 'recording'"
        class="btn-secondary px-3 py-1.5 text-xs"
        data-testid="mic-test-stop-recording"
        @click="stopRecording"
      >{{ t('mic_test_stop_recording') }}</button>
      <button
        v-else-if="state === 'playing'"
        class="btn-secondary px-3 py-1.5 text-xs"
        data-testid="mic-test-stop-playback"
        @click="stopPlayback"
      >{{ t('mic_test_stop_playback') }}</button>
      <button
        v-else
        class="btn-secondary px-3 py-1.5 text-xs"
        data-testid="mic-test-start"
        :disabled="!audioTrack"
        @click="start"
      >{{ t(recordingUrl ? 'mic_test_again' : 'mic_test_start') }}</button>
      <button
        v-if="state === 'ready' && recordingUrl"
        class="btn-secondary px-3 py-1.5 text-xs"
        data-testid="mic-test-replay"
        @click="playRecording"
      >{{ t('replay') }}</button>
    </div>
    <audio
      ref="playback"
      :src="recordingUrl || undefined"
      :muted="!speakerStatus"
      data-testid="mic-test-playback"
      @ended="state = 'ready'"
    />
  </div>
</template>
