<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue'
import { t } from '../lib/i18n'
import { deviceSpeaker, speakerStatus } from '../store/atoms'
import SvgAudio from './svg/audio.vue'
import SvgSpeaker from './svg/speaker.vue'
import VolumeExtractor from './use/volumeExtraction'

const props = defineProps<{
  stream: MediaStream
  audio: boolean
}>()

const RECORDING_SECONDS = 3
const METER_SEGMENTS = 16

type TestState = 'idle' | 'recording' | 'playing' | 'ready'

const state = ref<TestState>('idle')
const secondsLeft = ref(RECORDING_SECONDS)
const recordingUrl = ref('')
const failed = ref(false)
const playback = ref<HTMLAudioElement>()
const volumeValue = ref(0)
const playbackValue = ref(0)

let recorder: MediaRecorder | undefined
let chunks: Blob[] = []
let recordingTimer: number | undefined
let countdownTimer: number | undefined
let generation = 0
let extractor: VolumeExtractor | undefined
let animationFrame = 0
let recordingStartedAt = 0
let recordedLevels: { at: number; value: number }[] = []
let playbackLevelIndex = 0

const audioTrack = computed(() =>
  props.audio ? props.stream.getAudioTracks()[0] : undefined
)
const level = computed(() =>
  Math.min(
    100,
    Math.max(
      0,
      state.value === 'playing' ? playbackValue.value : volumeValue.value
    )
  )
)
const status = computed(() => {
  if (!audioTrack.value) return t('mic_test_unavailable')
  if (failed.value) return t('mic_test_failed')
  if (state.value === 'recording')
    return t('mic_test_recording', { seconds: secondsLeft.value })
  if (state.value === 'playing') return t('mic_test_playing')
  if (state.value === 'ready') return t('mic_test_ready')
  return ''
})
const isSegmentActive = (segment: number) =>
  level.value > ((segment - 1) * 100) / METER_SEGMENTS

const updatePlaybackLevel = () => {
  const element = playback.value
  if (!element || state.value !== 'playing') return
  const elapsed = element.currentTime * 1000
  while (
    playbackLevelIndex + 1 < recordedLevels.length &&
    recordedLevels[playbackLevelIndex + 1].at <= elapsed
  ) {
    playbackLevelIndex++
  }
  playbackValue.value = recordedLevels[playbackLevelIndex]?.value ?? 0
}

const stopMeter = () => {
  cancelAnimationFrame(animationFrame)
  extractor?.close()
  extractor = undefined
  volumeValue.value = 0
  playbackValue.value = 0
}

const startMeter = (track?: MediaStreamTrack) => {
  stopMeter()
  if (!track) return
  extractor = new VolumeExtractor(new MediaStream([track]))
  const updateVolume = () => {
    if (!extractor) return
    volumeValue.value = extractor.calculateVolume()
    if (state.value === 'recording') {
      recordedLevels.push({
        at: Date.now() - recordingStartedAt,
        value: volumeValue.value,
      })
    }
    updatePlaybackLevel()
    animationFrame = requestAnimationFrame(updateVolume)
  }
  updateVolume()
}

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
  recordedLevels = []
  playbackLevelIndex = 0
  playbackValue.value = 0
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

  playbackLevelIndex = 0
  playbackValue.value = recordedLevels[0]?.value ?? 0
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
    recordingStartedAt = Date.now()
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

watch(
  audioTrack,
  track => {
    reset()
    startMeter(track)
  },
  { immediate: true }
)
watch(deviceSpeaker, device => {
  const element = playback.value
  if (element?.setSinkId && device && device !== 'none') {
    void element.setSinkId(device).catch(() => {})
  }
})
onUnmounted(() => {
  reset()
  stopMeter()
})
</script>

<template>
  <section
    class="flex flex-col gap-1"
    :style="{ width: 'min(22.5rem, 92vw)' }"
    :aria-label="t('mic_test')"
    data-testid="mic-test"
    :data-state="state"
  >
    <div class="flex items-center gap-3 rounded-xl bg-control/60 px-3 py-2 ring-1 ring-line">
      <SvgSpeaker v-if="state === 'playing'" class="h-4 w-4 shrink-0 text-accent" />
      <SvgAudio
        v-else
        class="h-4 w-4 shrink-0"
        :class="audioTrack ? 'text-accent' : 'text-subtle'"
      />
      <div
        class="flex h-6 min-w-0 flex-1 items-center gap-1"
        role="meter"
        aria-valuemin="0"
        aria-valuemax="100"
        :aria-valuenow="level"
        :aria-label="state === 'playing' ? t('mic_test_playing') : t('microphone')"
        :data-level="level"
        data-testid="mic-test-meter"
      >
        <span
          v-for="segment in METER_SEGMENTS"
          :key="segment"
          class="h-1.5 min-w-0 flex-1 rounded-full transition-colors duration-75"
          :class="isSegmentActive(segment) ? 'bg-emerald-400' : 'bg-control-hover'"
        />
      </div>
      <div class="flex shrink-0 items-center gap-2">
        <button
          v-if="state === 'recording'"
          class="btn-secondary shrink-0 px-3 py-1 text-xs"
          data-testid="mic-test-stop-recording"
          @click="stopRecording"
        >{{ t('stop') }}</button>
        <button
          v-else-if="state === 'playing'"
          class="btn-secondary shrink-0 px-3 py-1 text-xs"
          data-testid="mic-test-stop-playback"
          @click="stopPlayback"
        >{{ t('stop') }}</button>
        <button
          v-else
          class="btn-secondary shrink-0 px-3 py-1 text-xs"
          data-testid="mic-test-start"
          :disabled="!audioTrack"
          @click="start"
        >{{ t(recordingUrl ? 'mic_test_again' : 'mic_test_action') }}</button>
        <button
          v-if="state === 'ready' && recordingUrl"
          class="btn-secondary shrink-0 px-3 py-1 text-xs"
          data-testid="mic-test-replay"
          @click="playRecording"
        >{{ t('replay') }}</button>
      </div>
    </div>
    <div
      v-if="failed || !audioTrack || state !== 'idle'"
      class="flex min-h-6 items-center justify-between gap-3 px-1 text-xs"
    >
      <p
        :class="failed ? 'text-danger' : 'text-muted'"
        :role="failed ? 'alert' : undefined"
        data-testid="mic-test-status"
      >{{ status }}</p>
    </div>
    <audio
      ref="playback"
      :src="recordingUrl || undefined"
      :muted="!speakerStatus"
      data-testid="mic-test-playback"
      @ended="state = 'ready'"
    />
  </section>
</template>
