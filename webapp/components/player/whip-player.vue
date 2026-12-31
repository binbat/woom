<script setup lang="ts">
import { watch } from 'vue'
import useWhipClient from '../use/whip'
import Detail from './detail.vue'
import Pin from './pin.vue'
import Player from './player.vue'

const props = defineProps<{
  streamId: string
  width: string
  pinned?: boolean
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
</script>

<template>
  <div class="relative flex flex-col" data-testid="video-tile" :data-stream-id="streamId">
    <Player :stream="whip.stream" :muted="true" :width="width" :audio="whip.userStatus.audioStartedAt > 0" :video="whip.userStatus.videoStartedAt > 0" :self="true" :facing-mode="whip.cameraFacingMode" :name="whip.userStatus.name" :avatar="whip.userStatus.avatar" />
    <Pin :pinned="pinned" :name="whip.userStatus.name" @toggle="emit('togglePin')" />
    <Detail :stream-id="streamId" :conn-status="whip.userStatus.state" :user-status="whip.userStatus" :restart="whip.mediaNegotiationFailed ? undefined : whip.restart" />
  </div>
</template>
