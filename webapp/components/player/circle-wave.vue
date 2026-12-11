<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue'

/**
 * Circular audio spectrum ring around the video-off avatar, in the style
 * of music-player "dial" effects: a dense ring of fine radial ticks that
 * pulses with the audio spectrum.
 */

const props = defineProps<{ stream: MediaStream }>()

const SIZE = 320
const RADIUS = 90
const MIN_LEN = 6
const MAX_EXTRA = 54
const TICKS = 72

const canvasRef = ref<HTMLCanvasElement>()
let audioContext: AudioContext | undefined
let raf = 0

const stop = () => {
  cancelAnimationFrame(raf)
  audioContext?.close().catch(() => {})
  audioContext = undefined
}

const start = () => {
  stop()
  const canvas = canvasRef.value
  const tracks = props.stream?.getAudioTracks() ?? []
  if (!canvas || !tracks.length) return
  const ctx = canvas.getContext('2d')
  if (!ctx) throw new Error('Canvas 2D context is not available')

  audioContext = new AudioContext()
  audioContext.resume().catch(() => {})
  const source = audioContext.createMediaStreamSource(new MediaStream(tracks))
  const analyser = audioContext.createAnalyser()
  analyser.fftSize = 512
  analyser.smoothingTimeConstant = 0.8
  source.connect(analyser)

  const data = new Uint8Array(analyser.frequencyBinCount)
  const center = SIZE / 2
  const half = TICKS / 2
  const maxBin = Math.min(data.length - 1, 48)

  const draw = () => {
    raf = requestAnimationFrame(draw)
    analyser.getByteFrequencyData(data)
    ctx.clearRect(0, 0, SIZE, SIZE)

    for (let i = 0; i < TICKS; i++) {
      // Mirror left and right halves across speech bins (1..48) so vocal
      // energy blooms symmetrically around the ring instead of bunching on one side.
      const idx = i < half ? i : TICKS - 1 - i
      const t = idx / (half - 1)
      const bin = 1 + Math.floor(t ** 1.4 * (maxBin - 1))
      const v = data[bin] / 255
      const angle = (i / TICKS) * Math.PI * 2 - Math.PI / 2
      const len = MIN_LEN + v * MAX_EXTRA
      const cos = Math.cos(angle)
      const sin = Math.sin(angle)

      ctx.strokeStyle = `rgba(129, 140, 248, ${0.25 + v * 0.75})`
      ctx.lineWidth = 3.5
      ctx.lineCap = 'round'
      ctx.beginPath()
      ctx.moveTo(center + cos * RADIUS, center + sin * RADIUS)
      ctx.lineTo(center + cos * (RADIUS + len), center + sin * (RADIUS + len))
      ctx.stroke()
    }
  }
  draw()
}

onMounted(start)
watch(() => props.stream, start)
onUnmounted(stop)
</script>

<template>
  <canvas
    ref="canvasRef"
    :width="SIZE"
    :height="SIZE"
    class="pointer-events-none absolute inset-0 h-full w-full"
    data-testid="circle-wave"
  />
</template>
