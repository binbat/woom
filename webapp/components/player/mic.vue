<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import SvgMic from '../svg/mic.vue'
import VolumeExtractor from '../use/volumeExtraction'

const props = defineProps<{
  stream: MediaStream
  audio?: boolean
  hidden?: boolean
}>()

const volumeValue = ref(0)
const level = computed(() => Math.min(100, Math.max(0, volumeValue.value)))
const active = computed(
  () => props.audio !== false && !props.hidden && level.value > 3
)

let extractor: VolumeExtractor | undefined
let animationFrame = 0

const stop = () => {
  cancelAnimationFrame(animationFrame)
  extractor?.close()
  extractor = undefined
  volumeValue.value = 0
}

watch(
  [() => props.stream, () => props.audio],
  ([stream, audio]) => {
    stop()
    if (audio !== false && stream.getAudioTracks().length) {
      extractor = new VolumeExtractor(stream)
      const updateVolume = () => {
        if (!extractor) return
        volumeValue.value = extractor.calculateVolume()
        animationFrame = requestAnimationFrame(updateVolume)
      }
      updateVolume()
    }
  },
  { immediate: true }
)

onUnmounted(stop)
</script>

<template>
  <div
    class="pointer-events-none absolute bottom-2 right-2 z-10 inline-grid h-7 w-7 place-items-center overflow-hidden rounded-full bg-slate-950/75 text-white ring-1 ring-white/15 backdrop-blur transition-opacity duration-200"
    :style="{ opacity: active ? '1' : '0' }"
    aria-hidden="true"
    data-testid="mic-indicator"
  >
    <div
      class="absolute inset-x-0 bottom-0 bg-emerald-500/80 transition-[height] duration-75"
      :style="{ height: `${level}%` }"
      data-testid="mic-level"
    />
    <SvgMic class="relative z-10 h-3.5 w-3.5" />
  </div>
</template>
