<script setup lang="ts">
import {
  computed,
  onBeforeUnmount,
  onMounted,
  onUnmounted,
  ref,
  watch,
} from 'vue'
import { t } from '../../lib/i18n'
import {
  isFullscreenSupported,
  isPictureInPictureSupported,
} from '../../lib/util'
import { deviceSpeaker, speakerStatus } from '../../store/atoms'
import Avatar from '../avatar.vue'
import SvgExitFullscreen from '../svg/exit-fullscreen.vue'
import SvgExitPictureInPicture from '../svg/exit-pip.vue'
import SvgFullscreen from '../svg/fullscreen.vue'
import SvgMuted from '../svg/muted.vue'
import SvgPictureInPicture from '../svg/pip.vue'
import SvgProgress from '../svg/progress.vue'
import SvgUnmuted from '../svg/unmuted.vue'
import CircleWave from './circle-wave.vue'
import Mic from './mic.vue'

const props = defineProps<{
  stream: MediaStream
  muted: boolean
  audio?: boolean
  video?: boolean
  width: string
  self: boolean
  screen?: boolean
  facingMode?: 'user' | 'environment'
  name?: string
  avatar?: string
  showAvatarName?: boolean
  showMicIndicator?: boolean
  disabledTip?: string
}>()
const emit = defineEmits<{
  playbackElement: [element: HTMLVideoElement | undefined]
}>()

const refVideo = ref<HTMLVideoElement>()
const refControls = ref<HTMLDivElement>()
const audioTrack = computed(() => props.stream.getAudioTracks()[0])
const videoTrack = computed(() => props.stream.getVideoTracks()[0])
const showControls = ref(false)
const isMuted = ref(false)
const isFullscreened = ref(false)
const isPictureInPictured = ref(false)
const hasTracks = computed(() => props.stream.getTracks().length > 0)
const mediaEnabled = computed(() => props.audio || props.video)
const mediaDisabledTip = computed(
  () =>
    props.disabledTip ||
    t(props.self ? 'all_your_media_disabled' : 'all_their_media_disabled')
)
const mirrorVideo = computed(
  () => props.self && !props.screen && props.facingMode !== 'environment'
)
const videoStyle = computed(() => ({
  ...(videoTrack.value
    ? { display: props.video ? 'inline' : 'none' }
    : { height: '0px' }),
  transform: mirrorVideo.value ? 'scaleX(-1)' : 'none',
}))

let timeoutId: number | undefined
let playPromise: Promise<void> | undefined

const handleMouseMove = () => {
  showControls.value = true
  if (timeoutId) clearTimeout(timeoutId)
  timeoutId = window.setTimeout(() => {
    showControls.value = false
  }, 2000)
}

const toggleMute = () => {
  isMuted.value = !isMuted.value
}

const toggleFullscreen = () => {
  const container = refVideo.value?.parentElement
  if (!container) return
  if (document.fullscreenElement) {
    document.exitFullscreen()
  } else {
    container.requestFullscreen()
  }
}

const togglePictureInPicture = () => {
  const container = refVideo.value
  if (!container) return
  if (document.pictureInPictureElement) {
    document.exitPictureInPicture()
  } else {
    container.requestPictureInPicture()
  }
}

const onFullScreenChange = () => {
  isFullscreened.value = !!document.fullscreenElement
}
const onEnterPictureInPicture = () => {
  isPictureInPictured.value = true
}
const onLeavePictureInPicture = () => {
  isPictureInPictured.value = false
}
const onVolumeChange = () => {
  if (refVideo.value) isMuted.value = refVideo.value.muted
}

onMounted(() => {
  const video = refVideo.value
  if (isFullscreenSupported)
    document.addEventListener('fullscreenchange', onFullScreenChange)
  if (isPictureInPictureSupported) {
    video?.addEventListener('enterpictureinpicture', onEnterPictureInPicture)
    video?.addEventListener('leavepictureinpicture', onLeavePictureInPicture)
  }
  video?.addEventListener('volumechange', onVolumeChange)
  const container = refControls.value?.parentElement
  container?.addEventListener('mousemove', handleMouseMove)
})

onUnmounted(() => {
  const video = refVideo.value
  document.removeEventListener('fullscreenchange', onFullScreenChange)
  video?.removeEventListener('enterpictureinpicture', onEnterPictureInPicture)
  video?.removeEventListener('leavepictureinpicture', onLeavePictureInPicture)
  video?.removeEventListener('volumechange', onVolumeChange)
  const container = refControls.value?.parentElement
  container?.removeEventListener('mousemove', handleMouseMove)
  if (timeoutId) clearTimeout(timeoutId)
})

watch(
  speakerStatus,
  status => {
    isMuted.value = !status
  },
  { immediate: true }
)

// play the audio track through a detached <audio> element so that the
// speaker device (setSinkId) and the mute button can be controlled
// independently of the <video> element
let audioEl: HTMLAudioElement | undefined
const teardownAudio = () => {
  const el = audioEl
  audioEl = undefined
  playPromise = undefined
  if (el) {
    el.pause()
    el.srcObject = null
    el.remove()
  }
}
const setupAudio = () => {
  teardownAudio()
  const track = audioTrack.value
  const video = refVideo.value
  if (!video) return
  video.muted = true
  if (track && props.audio && !props.muted) {
    const el = document.createElement('audio')
    el.srcObject = new MediaStream([track])
    el.muted = !speakerStatus.value || isMuted.value
    audioEl = el

    if (el.setSinkId) void el.setSinkId(deviceSpeaker.value).catch(() => {})
    playPromise = el.play()
    void playPromise.catch(() => {})
  }
}

const applyStream = () => {
  const video = refVideo.value
  if (!video) return
  if (!videoTrack.value) {
    video.srcObject = null
    return
  }
  video.srcObject = new MediaStream([videoTrack.value])
  void video.play().catch(() => {})
}

// NOTE: template refs are only attached after mount, so both bindings must
// be (re)applied from onMounted as well as on later changes
onMounted(() => {
  setupAudio()
  applyStream()
  emit('playbackElement', refVideo.value)
})
watch(
  [
    audioTrack,
    deviceSpeaker,
    speakerStatus,
    isMuted,
    () => props.audio,
    () => props.muted,
  ],
  setupAudio
)
watch(videoTrack, applyStream)
onBeforeUnmount(() => emit('playbackElement', undefined))
onUnmounted(() => {
  teardownAudio()
  if (refVideo.value) refVideo.value.srcObject = null
})
</script>

<!-- NOTE: iOS can't display video
https://webkit.org/blog/6784/new-video-policies-for-ios/ -->
<template>
  <div class="relative flex flex-col justify-center items-center aspect-ratio-[4/3] rounded-2xl bg-black/70 ring-1 ring-white/10 overflow-hidden shadow-xl" :style="{ width: width }">
    <div
      v-if="!video"
      class="absolute inset-0 flex flex-col items-center justify-center p-2"
      style="container-type: size"
      data-testid="video-off-avatar"
    >
      <div
        class="relative grid shrink-0 place-items-center"
        style="width: clamp(4.5rem, 62cqmin, 17rem); height: clamp(4.5rem, 62cqmin, 17rem)"
      >
        <CircleWave v-if="audioTrack && audio" :stream="stream" />
        <Avatar
          :name="name"
          :avatar="avatar"
          class="relative z-10 h-1/2 w-1/2 bg-indigo-600/85 font-bold text-white shadow-lg"
          style="font-size: clamp(1rem, 13cqmin, 3.25rem)"
        />
      </div>
      <p
        v-if="name && showAvatarName !== false"
        class="mt-1 max-w-full truncate px-4 leading-tight text-slate-300"
        style="font-size: clamp(0.7rem, 5cqmin, 1.125rem)"
        data-testid="video-off-name"
      >{{ name }}</p>
    </div>
    <p
      v-if="!mediaEnabled"
      class="absolute bottom-2 text-slate-400 text-xs transition-opacity duration-300"
      :class="showControls ? 'opacity-100' : 'opacity-0'"
    >{{ mediaDisabledTip }}</p>
    <SvgProgress v-if="mediaEnabled && !hasTracks" />
    <video
      ref="refVideo"
      class="aspect-ratio-[4/3] w-full h-full object-contain"
      :data-testid="self ? 'video-self' : 'video-remote'"
      :playsinline="true"
      :autoplay="true"
      :controls="false"
      :muted="true"
      :style="videoStyle"
    />
    <Mic v-if="showMicIndicator !== false" :stream="stream" :audio="audio" :hidden="showControls" />
    <div
      ref="refControls"
      class="absolute bottom-0 left-0 right-0 z-20 px-3 py-2 flex justify-between items-center bg-gradient-to-t from-black/80 to-transparent transition-opacity duration-300"
      :class="showControls ? 'opacity-100' : 'opacity-0 pointer-events-none'"
    >
      <button
        class="inline-grid place-items-center w-8 h-8 rounded-lg text-white transition-colors hover:bg-white/15"
        :class="muted ? 'opacity-0 pointer-events-none' : 'disabled:opacity-40'"
        :aria-label="t(isMuted ? 'unmute_audio' : 'mute_audio')"
        :data-tooltip="showControls && !muted ? t(isMuted ? 'unmute_audio' : 'mute_audio') : undefined"
        data-testid="player-mute-toggle"
        :disabled="!speakerStatus"
        @click="toggleMute"
      >
        <SvgMuted v-if="isMuted" />
        <SvgUnmuted v-else />
      </button>
      <div class="flex items-center gap-1">
        <button
          class="inline-grid place-items-center w-8 h-8 rounded-lg text-white transition-colors hover:bg-white/15 disabled:hidden"
          :aria-label="isFullscreened ? t('exit_fullscreen') : t('enter_fullscreen')"
          :data-tooltip="showControls ? t(isFullscreened ? 'exit_fullscreen' : 'enter_fullscreen') : undefined"
          data-testid="fullscreen-toggle"
          :disabled="!isFullscreenSupported || isPictureInPictured"
          @click="toggleFullscreen"
        >
          <SvgExitFullscreen v-if="isFullscreened" />
          <SvgFullscreen v-else />
        </button>
        <button
          class="inline-grid place-items-center w-8 h-8 rounded-lg text-white transition-colors hover:bg-white/15 disabled:hidden"
          :aria-label="t(isPictureInPictured ? 'exit_pip' : 'enter_pip')"
          :data-tooltip="showControls ? t(isPictureInPictured ? 'exit_pip' : 'enter_pip') : undefined"
          data-testid="pip-toggle"
          :disabled="!isPictureInPictureSupported || !video"
          @click="togglePictureInPicture"
        >
          <SvgExitPictureInPicture v-if="isPictureInPictured" />
          <SvgPictureInPicture v-else />
        </button>
      </div>
    </div>
  </div>
</template>
