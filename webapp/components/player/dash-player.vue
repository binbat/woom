<script setup lang="ts">
import type { MediaPlayerClass } from 'dashjs'
import { onMounted, onUnmounted, ref } from 'vue'
import { errorText } from '../../lib/i18n'

const props = defineProps<{ src: string; audioOnly?: boolean }>()

const videoEl = ref<HTMLMediaElement | null>(null)
const playbackError = ref<unknown>('')

let player: MediaPlayerClass | undefined
let disposed = false

type RequestInterceptor = Parameters<
  MediaPlayerClass['addRequestInterceptor']
>[0]

const authorizeRecordingRequests = (src: string): RequestInterceptor => {
  const manifest = new URL(src, window.location.href)
  const ticket = manifest.searchParams.get('ticket')
  const directory = manifest.pathname.slice(
    0,
    manifest.pathname.lastIndexOf('/') + 1
  )
  return async request => {
    if (ticket) {
      const url = new URL(request.url, manifest)
      if (
        url.origin === manifest.origin &&
        url.pathname.startsWith(directory)
      ) {
        url.searchParams.set('ticket', ticket)
        request.url = url.href
      }
    }
    return request
  }
}

onMounted(async () => {
  if (!videoEl.value) return
  // dash.js is heavy and rarely used: keep it out of the initial bundle
  const dashjs = await import('dashjs')
  if (disposed || !videoEl.value) return
  player = dashjs.MediaPlayer().create()
  player.addRequestInterceptor(authorizeRecordingRequests(props.src))
  player.on(dashjs.MediaPlayer.events.ERROR, () => {
    playbackError.value = 'Playback failed'
  })
  player.initialize(videoEl.value, props.src, false)
})

onUnmounted(() => {
  disposed = true
  player?.destroy()
  player = undefined
})
</script>

<template>
  <div class="flex flex-col gap-2" data-testid="dash-player">
    <audio v-if="audioOnly" ref="videoEl" class="w-full" controls data-testid="dash-audio" />
    <video
      v-else
      ref="videoEl"
      class="w-full rounded-xl bg-black max-h-96"
      data-testid="dash-video"
      controls
      playsinline
    />
    <p v-if="playbackError" class="text-xs text-danger" data-testid="dash-player-error">
      {{ errorText(playbackError) }}
    </p>
  </div>
</template>
