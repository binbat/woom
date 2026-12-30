<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, shallowRef, watch } from 'vue'
import { Stream, StreamState } from '../../lib/api'
import { t } from '../../lib/i18n'
import { registerPresentation, unregisterPresentation } from '../../store/atoms'
import SvgVideo from '../svg/video.vue'
import useWhepClient from '../use/whep'
import Detail from './detail.vue'
import Pin from './pin.vue'
import Player from './player.vue'

const props = defineProps<{
  pinned?: boolean
  presentationOnly?: boolean
  streamId: string
  userStatus: Stream
  width: string
  videoEnabled: boolean
  videoOverridden: boolean
  mainPlaybackElement?: HTMLVideoElement
}>()
const emit = defineEmits<{
  toggleVideo: []
  togglePin: []
  streamChange: [stream: MediaStream]
}>()

const whep = useWhepClient(props.streamId)
const tilePlaybackElement = shallowRef<HTMLVideoElement>()
const tileVideoVisible = computed(
  () => !props.presentationOnly && props.videoEnabled && props.userStatus.video
)
const playbackElement = computed(
  () =>
    props.mainPlaybackElement ??
    (tileVideoVisible.value ? tilePlaybackElement.value : undefined)
)
// The Player root positions its overlays. Only video issues follow the video;
// audio and connection issues stay next to the tile that plays the audio.
const issueTarget = computed(() =>
  whep.value.playbackIssue === 'video'
    ? props.mainPlaybackElement?.parentElement
    : undefined
)

watch(
  playbackElement,
  element => whep.value.setPlaybackElement(element ?? null),
  {
    immediate: true,
    flush: 'post',
  }
)

watch(
  () => whep.value.stream,
  stream => emit('streamChange', stream),
  { immediate: true }
)

watch(
  () => props.videoEnabled,
  enabled => {
    void whep.value.setVideoEnabled(enabled)
  },
  { immediate: true }
)

// Subscribing before the publisher's WHIP connection is fully established
// can bind to a publish session that gets replaced, leaving a connected
// but forever-muted track (seen with liveion 0.9). Subscribe only once the
// remote presence reports `connected`.
onMounted(() => {
  if (props.userStatus.state === StreamState.Connected) {
    void whep.value.start()
  }
})

watch(
  () => props.userStatus.state,
  (state, prev) => {
    if (state === StreamState.Connected && prev !== StreamState.Connected) {
      whep.value.restart()
    }
  }
)

// Release any tile <video> reference; WHEPContext lifetime is owned by
// useWhepClient reference counting so tile <-> overflow handoffs keep live audio.
onBeforeUnmount(() => {
  whep.value.setPlaybackElement(null)
  unregisterPresentation(props.streamId)
})

watch(
  () => props.userStatus,
  userStatus => {
    whep.value.setRemoteStatus(userStatus)
  },
  { immediate: true }
)

watch(
  [
    () => props.userStatus.screen,
    () => props.userStatus.screenStartedAt,
    () => whep.value.stream,
  ],
  () => {
    if (props.userStatus.screen) {
      registerPresentation(props.streamId, {
        streamId: props.streamId,
        name: `${props.userStatus.name}_Presentation`,
        stream: whep.value.stream,
        startedAt: props.userStatus.screenStartedAt,
      })
    } else {
      unregisterPresentation(props.streamId)
    }
  },
  { immediate: true }
)
</script>

<template>
  <span v-if="presentationOnly" class="hidden" data-testid="presentation-source" :data-stream-id="streamId" />
  <div v-else class="relative flex flex-col" data-testid="video-tile" :data-stream-id="streamId">
    <Player :stream="whep.stream" :muted="false" :width="width" :audio="userStatus.audio" :video="tileVideoVisible" :self="false" :name="userStatus.name" :avatar="userStatus.avatar" :show-avatar-name="videoEnabled" :disabled-tip="!videoEnabled && userStatus.video ? t('audio_only') : undefined" @playback-element="tilePlaybackElement = $event" />
    <Pin :pinned="pinned" :name="userStatus.name" @toggle="emit('togglePin')" />
    <Detail :stream-id="streamId" :conn-status="whep.connStatus" :user-status="userStatus" :restart="whep.restart" />
    <Teleport :to="issueTarget" :disabled="!issueTarget">
      <div
        v-if="whep.playbackIssue === 'recovery' || (whep.playbackIssue === 'video' && (issueTarget || tileVideoVisible))"
        role="status"
        class="absolute inset-x-2 top-12 z-10 rounded-lg bg-black/80 p-2 text-center text-xs text-white"
        data-testid="remote-playback-issue"
      >
        <p>{{ t(whep.playbackIssue === 'video' ? 'remote_video_unavailable' : 'recovery_exhausted') }}</p>
        <button
          type="button"
          class="mt-1 rounded px-2 py-1 underline hover:bg-white/15"
          data-testid="remote-playback-reconnect"
          @click="whep.restart"
        >{{ t('reconnect') }}</button>
      </div>
    </Teleport>
    <button
      v-if="userStatus.video && !userStatus.screen && (!videoEnabled || videoOverridden)"
      type="button"
      class="absolute bottom-2 left-1/2 z-10 inline-flex -translate-x-1/2 items-center gap-1 rounded-lg bg-black/70 px-2 py-1 text-xs whitespace-nowrap text-white shadow-md transition-colors hover:bg-slate-800"
      :aria-label="t(videoEnabled ? 'disable_video_for' : 'enable_video_for', { name: userStatus.name })"
      :data-tooltip="t(videoEnabled ? 'disable_video' : 'enable_video')"
      data-testid="remote-video-toggle"
      :data-stream-id="streamId"
      :data-video-enabled="videoEnabled ? 'true' : 'false'"
      @click="emit('toggleVideo')"
    >
      <SvgVideo class="h-4 w-4" />
      <span>{{ videoEnabled ? t('disable') : t('enable') }}</span>
    </button>
  </div>
</template>
