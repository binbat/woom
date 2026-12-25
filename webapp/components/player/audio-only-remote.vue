<script setup lang="ts">
import { onBeforeUnmount, onMounted, watch } from 'vue'
import { type Stream, StreamState } from '../../lib/api'
import useWhepClient from '../use/whep'
import Player from './player.vue'

const props = defineProps<{
  streamId: string
  userStatus: Stream
}>()

const whep = useWhepClient(props.streamId)
let active = true

onBeforeUnmount(() => {
  active = false
})

watch(
  () => props.userStatus,
  userStatus => whep.value.setRemoteStatus(userStatus),
  { immediate: true }
)

onMounted(async () => {
  await whep.value.setVideoEnabled(false)
  if (active && props.userStatus.state === StreamState.Connected) {
    void whep.value.restart()
  }
})

watch(
  () => props.userStatus.state,
  (state, previous) => {
    if (state === StreamState.Connected && previous !== StreamState.Connected) {
      void whep.value.restart()
    }
  }
)
</script>

<template>
  <div
    class="hidden"
    data-testid="audio-only-remote"
    :data-stream-id="streamId"
    :data-connection-state="whep.connStatus"
  >
    <Player
      :stream="whep.stream"
      :muted="false"
      :audio="userStatus.audio"
      :video="false"
      width="0"
      :self="false"
      :name="userStatus.name"
      :show-avatar-name="false"
    />
  </div>
</template>
