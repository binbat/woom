<script setup lang="ts">
import copy from 'copy-to-clipboard'
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { Device, deviceNone } from '../lib/device'
import { errorText, t } from '../lib/i18n'
import { getStorageUserId } from '../lib/storage'
import { isMobile, isScreenShareSupported } from '../lib/util'
import {
  deviceSpeaker,
  meetingId,
  roomInfo,
  speakerStatus,
} from '../store/atoms'
import { setting } from '../store/setting'
import MobileSheet from './mobile-sheet.vue'
import Settings from './settings.vue'
import SvgAudio from './svg/audio.vue'
import SvgBackground from './svg/background.vue'
import SvgBackgroundCancel from './svg/background-cancel.vue'
import SvgClose from './svg/close.vue'
import SvgCopy from './svg/copy.vue'
import SvgDone from './svg/done.vue'
import Loading from './svg/loading.vue'
import SvgMore from './svg/more.vue'
import SvgPresentToAll from './svg/present.vue'
import SvgPresentCancel from './svg/present-cancel.vue'
import SvgSetting from './svg/setting.vue'
import SvgSpeaker from './svg/speaker.vue'
import SvgSwitchCamera from './svg/switch-camera.vue'
import SvgVideo from './svg/video.vue'
import useScreenShareClient from './use/screenShare'
import useWhipClient from './use/whip'

const props = defineProps<{
  streamId: string
  prejoin?: boolean
}>()

const emit = defineEmits<{
  mediaState: [
    state: {
      initializing: boolean
      videoDenied: boolean
      audioDenied: boolean
    },
  ]
}>()

const mediaInitializing = ref(true)
const videoDenied = ref(false)
const audioDenied = ref(false)
const copiedLink = ref(false)
let copyTimer: number | undefined

const isNotAllowed = (e: unknown) =>
  e instanceof DOMException && e.name === 'NotAllowedError'

const onCopyMeetingLink = () => {
  copy(`${location.origin}/${meetingId.value}`)
  copiedLink.value = true
  if (copyTimer !== undefined) window.clearTimeout(copyTimer)
  copyTimer = window.setTimeout(() => {
    copyTimer = undefined
    copiedLink.value = false
  }, 1500)
}

const compactMedia = window.matchMedia(
  props.prejoin
    ? '(max-width: 767px), (max-width: 1023px) and (max-height: 700px)'
    : '(max-width: 1023px)'
)
const compact = ref(compactMedia.matches)
const updateCompact = () => {
  compact.value = compactMedia.matches
}

function toDevice(info: MediaDeviceInfo): Device {
  const deviceId = info.deviceId
  let label = info.label
  if (label.length <= 0) {
    label = `${info.kind} (${deviceId.substring(0, 8)})`
  }
  return { deviceId, label }
}

const permissionAudio = ref('')
const permissionVideo = ref('')

const loadingSpeaker = ref(false)
const loadingAudio = ref(false)
const loadingVideo = ref(false)
const loadingScreen = ref(false)
const loadingBackground = ref(false)

const DEVICE_ERROR_TIMEOUT_MS = 5000
const deviceError = ref<unknown>('')
let deviceErrorTimer: number | undefined

const clearDeviceErrorTimer = () => {
  if (deviceErrorTimer !== undefined) {
    window.clearTimeout(deviceErrorTimer)
    deviceErrorTimer = undefined
  }
}

watch(deviceError, value => {
  clearDeviceErrorTimer()
  if (value) {
    deviceErrorTimer = window.setTimeout(() => {
      deviceErrorTimer = undefined
      deviceError.value = ''
    }, DEVICE_ERROR_TIMEOUT_MS)
  }
})

const whip = useWhipClient(props.streamId)
const screenShare = useScreenShareClient(props.streamId)
const virtualBackgroundEnabled = computed(
  () => whip.value.virtualBackgroundEnabled
)

const deviceSpeakerList = ref<Device[]>([deviceNone])
const deviceAudio = ref<Device[]>([deviceNone])
const deviceVideo = ref<Device[]>([deviceNone])

const isSetting = ref(false)
const mobileActionsOpen = ref(false)
const moreErrorHost = ref<HTMLElement | null>(null)

const localUserId = getStorageUserId()

const permissionsQuery = async () =>
  (
    await Promise.all(
      ['camera', 'microphone'].map(
        // NOTE:
        // Firefox don't have `camera` and `microphone` in permissions
        // https://developer.mozilla.org/en-US/docs/Web/API/Permissions/query#name
        i => navigator.permissions.query({ name: i as PermissionName })
      )
    )
  ).forEach(status => {
    // Chrome: audio_capture, video_capture
    // Safari: microphone, camera
    if (status.name === 'audio_capture' || status.name === 'microphone') {
      permissionAudio.value = status.state
      if (status.state === 'denied') audioDenied.value = true
      else if (status.state === 'granted') audioDenied.value = false
    }
    if (status.name === 'video_capture' || status.name === 'camera') {
      permissionVideo.value = status.state
      if (status.state === 'denied') videoDenied.value = true
      else if (status.state === 'granted') videoDenied.value = false
    }
  })

const reportDeviceError = (e: unknown) => {
  deviceError.value = e
}

const probeMedia = async (constraints: MediaStreamConstraints) => {
  const stream = await navigator.mediaDevices.getUserMedia(constraints)
  stream.getTracks().forEach(track => {
    track.stop()
  })
}

const updateDeviceList = async (skipProbe = false) => {
  try {
    if (!skipProbe) {
      try {
        await probeMedia({ audio: true, video: true })
        audioDenied.value = false
        videoDenied.value = false
      } catch {
        try {
          await probeMedia({ audio: true })
          audioDenied.value = false
        } catch (e) {
          if (isNotAllowed(e)) audioDenied.value = true
        }
        try {
          await probeMedia({ video: true })
          videoDenied.value = false
        } catch (e) {
          if (isNotAllowed(e)) videoDenied.value = true
        }
      }
    }

    const devices = (await navigator.mediaDevices.enumerateDevices()).filter(
      i => !!i.deviceId
    )
    const speakers = devices.filter(i => i.kind === 'audiooutput').map(toDevice)
    const audios = devices.filter(i => i.kind === 'audioinput').map(toDevice)
    const videos = devices.filter(i => i.kind === 'videoinput').map(toDevice)
    deviceSpeakerList.value = speakers
    deviceAudio.value = audios
    deviceVideo.value = videos

    if (deviceSpeaker.value === deviceNone.deviceId && speakers[0]) {
      deviceSpeaker.value = speakers[0].deviceId
    }
    if (whip.value.currentDeviceAudio === deviceNone.deviceId && audios[0]) {
      try {
        await whip.value.setCurrentDeviceAudio(audios[0].deviceId)
      } catch {
        /* permission can be granted later from the device controls */
      }
    }
    if (
      !whip.value.videoUnavailable &&
      whip.value.currentDeviceVideo === deviceNone.deviceId &&
      videos[0]
    ) {
      try {
        await whip.value.setCurrentDeviceVideo(videos[0].deviceId)
      } catch {
        /* permission can be granted later from the device controls */
      }
    }
  } catch (e) {
    reportDeviceError(e)
  }
}

const handleDeviceChange = () => {
  void updateDeviceList()
}

const init = async () => {
  mediaInitializing.value = true
  try {
    try {
      await probeMedia({ video: true, audio: true })
      audioDenied.value = false
      videoDenied.value = false
      await permissionsQuery()
    } catch {
      try {
        await probeMedia({ audio: true })
        audioDenied.value = false
        await permissionsQuery()
      } catch (e) {
        if (isNotAllowed(e)) audioDenied.value = true
      }
      try {
        await probeMedia({ video: true })
        videoDenied.value = false
        await permissionsQuery()
      } catch (e) {
        if (isNotAllowed(e)) videoDenied.value = true
      }
    }
    await updateDeviceList(true)
  } finally {
    mediaInitializing.value = false
  }
}

watch(
  [
    mediaInitializing,
    videoDenied,
    audioDenied,
    permissionVideo,
    permissionAudio,
  ],
  () => {
    emit('mediaState', {
      initializing: mediaInitializing.value,
      videoDenied: videoDenied.value || permissionVideo.value === 'denied',
      audioDenied: audioDenied.value || permissionAudio.value === 'denied',
    })
  },
  { immediate: true }
)

defineExpose({
  retryPermissions: init,
})

onMounted(() => {
  updateCompact()
  compactMedia.addEventListener('change', updateCompact)
  void init()
  navigator.mediaDevices.addEventListener('devicechange', handleDeviceChange)
})

onUnmounted(() => {
  compactMedia.removeEventListener('change', updateCompact)
  clearDeviceErrorTimer()
  if (copyTimer !== undefined) window.clearTimeout(copyTimer)
  navigator.mediaDevices.removeEventListener('devicechange', handleDeviceChange)
})

const onChangedDeviceSpeaker = async (current: string) => {
  loadingSpeaker.value = true
  try {
    deviceSpeaker.value = current
  } finally {
    loadingSpeaker.value = false
  }
}

const onChangedDeviceAudio = async (current: string) => {
  loadingAudio.value = true
  deviceError.value = ''
  try {
    await whip.value.setCurrentDeviceAudio(current)
    audioDenied.value = false
  } catch (e) {
    if (isNotAllowed(e)) audioDenied.value = true
    reportDeviceError(e)
  } finally {
    loadingAudio.value = false
  }
}

const onChangedDeviceVideo = async (
  current: string,
  constraints?: MediaTrackConstraints
) => {
  loadingVideo.value = true
  deviceError.value = ''
  try {
    await whip.value.setCurrentDeviceVideo(current, constraints)
    videoDenied.value = false
  } catch (e) {
    if (isNotAllowed(e)) videoDenied.value = true
    reportDeviceError(e)
  } finally {
    loadingVideo.value = false
  }
}

const screenResolutions = [
  { label: 'resolution_720_default', value: '720' },
  { label: '1080p', value: '1080' },
  { label: 'native', value: 'native' },
] as const

watch(
  [
    () => roomInfo.value.presenter,
    () => screenShare.value.starting,
    () => screenShare.value.registered,
  ],
  ([presenter, starting, registered]) => {
    if (
      presenter &&
      presenter !== localUserId &&
      (starting || registered || screenShare.value.userStatus.screen)
    ) {
      void screenShare.value.stop()
    }
  },
  { immediate: true }
)

const toggleEnableScreen = async () => {
  loadingScreen.value = true
  deviceError.value = ''
  try {
    if (screenShare.value.userStatus.screen) {
      await screenShare.value.stop()
    } else {
      const height = Number.parseInt(setting.screenShareResolution, 10)
      const constraints = Number.isNaN(height) ? {} : { height }
      await screenShare.value.setStream(meetingId.value, constraints)
    }
  } catch (e) {
    reportDeviceError(e)
  } finally {
    loadingScreen.value = false
  }
}

const canShareScreen = computed(
  () =>
    !props.prejoin &&
    (screenShare.value.userStatus.screen ||
      (!screenShare.value.videoUnavailable &&
        isScreenShareSupported &&
        (!roomInfo.value.presenter ||
          roomInfo.value.presenter === localUserId)))
)

const showCameraSwitch = computed(
  () =>
    isMobile &&
    !whip.value.videoUnavailable &&
    whip.value.currentDeviceVideo !== deviceNone.deviceId
)
const onSwitchCamera = async () => {
  loadingVideo.value = true
  deviceError.value = ''
  try {
    await whip.value.switchCamera()
  } catch (e) {
    reportDeviceError(e)
  } finally {
    loadingVideo.value = false
  }
}

const onChangeScreenShareResolution = async (resolution: string) => {
  setting.screenShareResolution = resolution
  if (!screenShare.value.userStatus.screen) return
  loadingScreen.value = true
  deviceError.value = ''
  try {
    const height = Number.parseInt(resolution, 10)
    const constraints = Number.isNaN(height) ? {} : { height }
    await screenShare.value.updateStream(constraints)
  } catch (e) {
    reportDeviceError(e)
  } finally {
    loadingScreen.value = false
  }
}

const onToggleSpeaker = async () => {
  loadingSpeaker.value = true
  try {
    speakerStatus.value = !speakerStatus.value
  } finally {
    loadingSpeaker.value = false
  }
}

const onToggleAudio = async () => {
  loadingAudio.value = true
  deviceError.value = ''
  try {
    await whip.value.toggleEnableAudio()
    if (whip.value.userStatus.audio) audioDenied.value = false
  } catch (e) {
    if (isNotAllowed(e)) audioDenied.value = true
    reportDeviceError(e)
  } finally {
    loadingAudio.value = false
  }
}

const onToggleVideo = async () => {
  loadingVideo.value = true
  deviceError.value = ''
  try {
    await whip.value.toggleEnableVideo()
    if (whip.value.userStatus.video) videoDenied.value = false
  } catch (e) {
    if (isNotAllowed(e)) videoDenied.value = true
    reportDeviceError(e)
  } finally {
    loadingVideo.value = false
  }
}

const onToggleBackground = async () => {
  loadingBackground.value = true
  deviceError.value = ''
  try {
    await whip.value.toggleEnableVirtualBackground()
  } catch (e) {
    reportDeviceError(e)
  } finally {
    loadingBackground.value = false
  }
}

const selectValue = (e: Event) => (e.target as HTMLSelectElement).value
</script>

<template>
  <div :class="compact ? 'contents' : 'flex flex-nowrap items-center justify-center gap-2'">
    <div class="control-group" :class="{ hidden: compact }">
      <button class="icon-btn" :aria-label="t(speakerStatus ? 'mute_speaker' : 'unmute_speaker')" :data-tooltip="t(speakerStatus ? 'mute_speaker' : 'unmute_speaker')" data-testid="toggle-speaker" :disabled="loadingSpeaker" @click="onToggleSpeaker">
        <Loading v-if="loadingSpeaker" />
        <SvgSpeaker v-else />
      </button>
      <div class="relative w-0 h-10 pointer-events-none">
        <div v-if="!speakerStatus" class="absolute -left-9 top-1/2 w-8 h-0.5 bg-rose-500 rounded-full rotate-45"></div>
      </div>
      <div class="relative grid place-items-center w-4 h-10" :class="{ hidden: compact }">
        <select
          class="absolute inset-0 opacity-0 cursor-pointer"
          :value="deviceSpeaker"
          :aria-label="t('select_speaker')"
          :data-tooltip="t('select_speaker')"
          data-testid="speaker-select"
          :disabled="loadingSpeaker"
          @change="onChangedDeviceSpeaker(selectValue($event))"
        >
          <option v-for="device in deviceSpeakerList" :key="device.deviceId" :value="device.deviceId">{{ device.deviceId === 'none' ? t('none') : device.deviceId === 'screen' ? t('screen') : device.label }}</option>
        </select>
        <span class="pointer-events-none text-muted text-xs">&#9662;</span>
      </div>
    </div>

    <div class="control-group" :class="{ 'border-0 bg-transparent p-0': compact }">
      <button class="icon-btn" :aria-label="t(whip.userStatus.audio ? 'mute_microphone' : 'unmute_microphone')" :data-tooltip="t(whip.userStatus.audio ? 'mute_microphone' : 'unmute_microphone')" data-testid="toggle-audio" :disabled="loadingAudio" @click="onToggleAudio">
        <Loading v-if="loadingAudio" />
        <SvgAudio v-else />
      </button>
      <div class="relative w-0 h-10 pointer-events-none">
        <div v-if="permissionAudio !== 'granted'" class="absolute -left-4 top-0.5 w-1.5 h-1.5 bg-orange-500 rounded-full"></div>
        <div v-if="!whip.userStatus.audio" class="absolute -left-9 top-1/2 w-8 h-0.5 bg-rose-500 rounded-full rotate-45"></div>
      </div>
      <div class="relative grid place-items-center w-4 h-10" :class="{ hidden: compact }">
        <select
          class="absolute inset-0 opacity-0 cursor-pointer"
          :value="whip.currentDeviceAudio"
          :aria-label="t('select_microphone')"
          :data-tooltip="t('select_microphone')"
          data-testid="audio-select"
          :disabled="loadingAudio"
          @change="onChangedDeviceAudio(selectValue($event))"
        >
          <option v-for="device in deviceAudio" :key="device.deviceId" :value="device.deviceId">{{ device.deviceId === 'none' ? t('none') : device.deviceId === 'screen' ? t('screen') : device.label }}</option>
        </select>
        <span class="pointer-events-none text-muted text-xs">&#9662;</span>
      </div>
    </div>

    <div class="control-group" :class="{ 'border-0 bg-transparent p-0': compact }">
      <button class="icon-btn" :aria-label="t(whip.userStatus.video ? 'turn_off_camera' : 'turn_on_camera')" :data-tooltip="t(whip.userStatus.video ? 'turn_off_camera' : 'turn_on_camera')" data-testid="toggle-video" :data-active="whip.userStatus.video ? 'true' : 'false'" :disabled="loadingVideo || whip.videoUnavailable" @click="onToggleVideo">
        <Loading v-if="loadingVideo" />
        <SvgVideo v-else />
      </button>
      <div class="relative w-0 h-10 pointer-events-none">
        <div v-if="permissionVideo !== 'granted'" class="absolute -left-4 top-0.5 w-1.5 h-1.5 bg-orange-500 rounded-full"></div>
        <div v-if="!whip.userStatus.video" class="absolute -left-9 top-1/2 w-8 h-0.5 bg-rose-500 rounded-full rotate-45"></div>
      </div>
      <div class="relative grid place-items-center w-4 h-10" :class="{ hidden: compact }">
        <select
          class="absolute inset-0 opacity-0 cursor-pointer"
          :value="whip.currentDeviceVideo"
          :aria-label="t('select_camera')"
          :data-tooltip="t('select_camera')"
          data-testid="video-select"
          :disabled="loadingVideo || whip.videoUnavailable"
          @change="onChangedDeviceVideo(selectValue($event))"
        >
          <option v-for="device in deviceVideo" :key="device.deviceId" :value="device.deviceId">{{ device.deviceId === 'none' ? t('none') : device.deviceId === 'screen' ? t('screen') : device.label }}</option>
        </select>
        <span class="pointer-events-none text-muted text-xs">&#9662;</span>
      </div>
      <button v-if="showCameraSwitch" class="icon-btn" :class="{ hidden: compact }" :aria-label="t('switch_camera')" :data-tooltip="t('switch_camera')" data-testid="switch-camera" :disabled="loadingVideo" @click="onSwitchCamera">
        <SvgSwitchCamera />
      </button>
    </div>

    <div class="control-group" :class="{ hidden: compact }">
      <button class="icon-btn" :aria-label="t(virtualBackgroundEnabled ? 'disable_virtual_background' : 'enable_virtual_background')" :data-tooltip="t(virtualBackgroundEnabled ? 'disable_virtual_background' : 'enable_virtual_background')" data-testid="toggle-background" :data-active="virtualBackgroundEnabled" :disabled="loadingBackground || !whip.userStatus.video" @click="onToggleBackground">
        <Loading v-if="loadingBackground" />
        <SvgBackgroundCancel v-else-if="virtualBackgroundEnabled" />
        <SvgBackground v-else />
      </button>
    </div>

    <div v-if="!setting.screenShareButtonShowed" class="control-group" :class="{ hidden: compact }">
      <button
        class="icon-btn"
        :aria-label="t(screenShare.userStatus.screen ? 'stop_sharing' : 'share_screen')"
        :data-tooltip="t(screenShare.userStatus.screen ? 'stop_sharing' : 'share_screen')"
        data-testid="toggle-screen"
        :data-active="screenShare.userStatus.screen ? 'true' : 'false'"
        :disabled="loadingScreen || screenShare.starting || !canShareScreen"
        @click="toggleEnableScreen()"
      >
        <Loading v-if="loadingScreen" />
        <SvgPresentCancel v-else-if="screenShare.userStatus.screen" />
        <SvgPresentToAll v-else />
      </button>
      <div class="relative grid place-items-center w-4 h-10" :class="{ hidden: compact }">
        <select
          class="absolute inset-0 opacity-0 cursor-pointer"
          :value="setting.screenShareResolution"
          :aria-label="t('select_screen_share_resolution')"
          :data-tooltip="t('select_screen_share_resolution')"
          data-testid="screen-resolution"
          :disabled="loadingScreen || screenShare.starting || !canShareScreen"
          @change="onChangeScreenShareResolution(selectValue($event))"
        >
          <option v-for="r in screenResolutions" :key="r.label" :value="r.value">{{ r.label === '1080p' ? r.label : t(r.label) }}</option>
        </select>
        <span class="pointer-events-none text-muted text-xs">&#9662;</span>
      </div>
    </div>

    <div class="control-group" :class="{ hidden: compact }">
      <button class="icon-btn" :aria-label="t('settings')" :data-tooltip="t('settings')" data-testid="settings-toggle" @click="isSetting = true">
        <SvgSetting />
      </button>
    </div>

    <button class="icon-btn" :class="compact ? 'order-5' : 'hidden'" :aria-label="t('more_options')" :data-tooltip="t('more_options')" data-testid="more-toggle" @click="mobileActionsOpen = true">
      <SvgMore />
    </button>

    <MobileSheet v-if="mobileActionsOpen" test-id="more-menu" :label="t('more_options')" @close="mobileActionsOpen = false">
      <div class="flex items-center justify-between border-b border-line px-4 py-2">
        <h2 class="text-sm font-semibold">{{ t('more') }}</h2>
        <button class="icon-btn border-0 bg-transparent" :aria-label="t('close_more_options')" data-testid="more-close" @click="mobileActionsOpen = false">
          <SvgClose />
        </button>
      </div>
      <div class="grid gap-1 overflow-y-auto p-3">
        <button v-if="!props.prejoin && meetingId" class="meeting-menu-item" data-testid="mobile-copy-meeting-link" @click="onCopyMeetingLink">
          <SvgDone v-if="copiedLink" class="text-success" />
          <SvgCopy v-else />
          <span class="flex-1">{{ t('copy_meeting_link') }}</span>
          <code class="font-mono text-xs text-muted">{{ copiedLink ? t('copied') : meetingId }}</code>
        </button>
        <button class="meeting-menu-item" data-testid="mobile-toggle-speaker" :disabled="loadingSpeaker" @click="onToggleSpeaker">
          <Loading v-if="loadingSpeaker" />
          <SvgSpeaker v-else />
          <span class="flex-1">{{ t('speaker') }}</span>
          <span class="text-xs text-muted">{{ speakerStatus ? t('on') : t('off') }}</span>
        </button>
        <button v-if="showCameraSwitch" class="meeting-menu-item" data-testid="mobile-switch-camera" :disabled="loadingVideo" @click="onSwitchCamera">
          <SvgSwitchCamera />
          <span class="flex-1">{{ t('switch_camera') }}</span>
        </button>
        <button class="meeting-menu-item" :aria-pressed="virtualBackgroundEnabled" data-testid="mobile-toggle-background" :data-active="virtualBackgroundEnabled" :disabled="loadingBackground || !whip.userStatus.video" @click="onToggleBackground">
          <Loading v-if="loadingBackground" />
          <SvgBackgroundCancel v-else-if="virtualBackgroundEnabled" />
          <SvgBackground v-else />
          <span class="flex-1">{{ t('virtual_background') }}</span>
          <span class="text-xs text-muted">{{ virtualBackgroundEnabled ? t('on') : t('off') }}</span>
        </button>
        <button v-if="!setting.screenShareButtonShowed && isScreenShareSupported" class="meeting-menu-item" data-testid="mobile-toggle-screen" :data-active="screenShare.userStatus.screen ? 'true' : 'false'" :disabled="loadingScreen || screenShare.starting || !canShareScreen" @click="toggleEnableScreen(); mobileActionsOpen = false">
          <Loading v-if="loadingScreen" />
          <SvgPresentCancel v-else-if="screenShare.userStatus.screen" />
          <SvgPresentToAll v-else />
          <span class="flex-1">{{ screenShare.userStatus.screen ? t('stop_sharing') : t('share_screen') }}</span>
        </button>
        <button class="meeting-menu-item" data-testid="mobile-settings-toggle" @click="mobileActionsOpen = false; isSetting = true">
          <SvgSetting />
          <span class="flex-1">{{ t('settings') }}</span>
        </button>
      </div>
      <div ref="moreErrorHost" class="contents" />
    </MobileSheet>

    <Teleport :to="mobileActionsOpen && moreErrorHost ? moreErrorHost : 'body'">
      <div
        v-if="deviceError"
        class="pointer-events-none fixed inset-x-0 z-40 flex justify-center px-4 pt-[3.25rem] lg:pt-3"
        :style="{ top: 'env(safe-area-inset-top, 0px)' }"
      >
        <div
          class="pointer-events-auto flex max-w-full items-center gap-2 rounded-xl border border-line bg-panel py-1.5 pl-3.5 pr-1.5 text-left text-xs text-danger shadow-2xl backdrop-blur-md sm:max-w-lg"
          role="alert"
          data-testid="device-error"
        >
          <span class="min-w-0 leading-snug">{{ errorText(deviceError) }}</span>
          <button
            type="button"
            class="inline-grid h-8 w-8 shrink-0 place-items-center rounded-lg bg-transparent text-muted transition-colors hover:bg-control-hover hover:text-heading lg:h-7 lg:w-7"
            :aria-label="t('close_error')"
            data-testid="device-error-dismiss"
            @click="deviceError = ''"
          >
            <SvgClose class="h-5 w-5" />
          </button>
        </div>
      </div>
    </Teleport>
    <Settings v-if="isSetting" :stream-id="streamId" @close="isSetting = false" />
  </div>
</template>
