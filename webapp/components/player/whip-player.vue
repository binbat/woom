<script setup lang="ts">
import { onUnmounted, watch } from 'vue'
import { registerPresentation, unregisterPresentation } from '../../store/atoms'
import useWhipClient from '../use/whip'
import Detail from './detail.vue'
import Pin from './pin.vue'
import Player from './player.vue'

const props = defineProps<{
  streamId: string
  width: string
  pinned?: boolean
  showScreen?: boolean
}>()
const emit = defineEmits<{
  togglePin: []
  streamChange: [stream: MediaStream]
}>()

const whip = useWhipClient(props.streamId)

watch(
  () => whip.value.stream,
  stream => emit('streamChange', stream),
  { immediate: true }
)

watch(
  [() => whip.value.userStatus.screen, () => whip.value.stream],
  () => {
    if (whip.value.userStatus.screen) {
      registerPresentation(props.streamId, {
        streamId: props.streamId,
        name: `${whip.value.userStatus.name}_Presentation`,
        stream: whip.value.stream,
      })
    } else {
      unregisterPresentation(props.streamId)
    }
  },
  { immediate: true }
)

onUnmounted(() => unregisterPresentation(props.streamId))
</script>

<template>
  <div class="relative flex flex-col" data-testid="video-tile" :data-stream-id="streamId">
    <Player :stream="whip.stream" :muted="true" :width="width" :audio="whip.userStatus.audio" :video="whip.userStatus.video && (!whip.userStatus.screen || showScreen)" :self="true" :screen="whip.userStatus.screen" :facing-mode="whip.cameraFacingMode" :name="whip.userStatus.name" :avatar="whip.userStatus.avatar" />
    <Pin :pinned="pinned" :name="whip.userStatus.name" @toggle="emit('togglePin')" />
    <Detail :stream-id="streamId" :conn-status="whip.userStatus.state" :user-status="whip.userStatus" :restart="whip.mediaNegotiationFailed ? undefined : whip.restart" />
  </div>
</template>
