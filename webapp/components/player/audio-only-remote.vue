<script setup lang="ts">
import { onMounted, watch } from 'vue'
import { type Stream, StreamState } from '../../lib/api'
import { useAudioPlayback } from '../use/audioPlayback'
import useWhepClient from '../use/whep'

const props = defineProps<{
  streamId: string
  userStatus: Stream
}>()

const whep = useWhepClient(props.streamId)

useAudioPlayback({
  stream: () => whep.value.stream,
  remoteAudio: () => props.userStatus.audioStartedAt > 0,
})

watch(
  () => props.userStatus,
  userStatus => whep.value.setRemoteStatus(userStatus),
  { immediate: true }
)

onMounted(() => {
  whep.value.setPlaybackElement(null)
  void whep.value.setVideoEnabled(false)
  if (props.userStatus.state === StreamState.Connected) {
    void whep.value.start()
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
  <span
    class="hidden"
    data-testid="audio-only-remote"
    :data-stream-id="streamId"
    :data-connection-state="whep.connStatus"
  />
</template>
