<script setup lang="ts">
import { computed, onUnmounted, ref } from 'vue'
import type { Caption } from '../lib/api'
import { setting } from '../store/setting'

const EXPIRY_SECONDS = 8
const MAX_VISIBLE = 3
const MAX_DISPLAY_CHARS = 26

const props = defineProps<{ captions: Caption[] }>()

// tick so segments expire on schedule even when no new caption events arrive
const now = ref(Date.now())
const ticker = window.setInterval(() => {
  now.value = Date.now()
}, 1000)
onUnmounted(() => window.clearInterval(ticker))

// server ts is unix seconds
const visible = computed(() =>
  props.captions
    .filter(c => {
      const translatedAt = setting.captionTranslationEnabled
        ? (c.translationTs?.[setting.captionLanguage] ?? 0)
        : 0
      return now.value / 1000 - Math.max(c.ts, translatedAt) < EXPIRY_SECONDS
    })
    .slice(-MAX_VISIBLE)
)

const splitForDisplay = (text: string) => {
  const remaining = [...text.trim()]
  const lines: string[] = []
  while (remaining.length > MAX_DISPLAY_CHARS) {
    const minBreak = Math.floor(MAX_DISPLAY_CHARS * 0.55)
    let splitAt = -1
    for (let index = minBreak; index < MAX_DISPLAY_CHARS; index++) {
      if (/[，,。.!！？?；;、\s]/u.test(remaining[index])) splitAt = index + 1
    }
    if (splitAt < 0) splitAt = MAX_DISPLAY_CHARS
    lines.push(remaining.splice(0, splitAt).join('').trim())
    while (/\s/u.test(remaining[0] ?? '')) remaining.shift()
  }
  if (remaining.length) lines.push(remaining.join('').trim())
  return lines
}
</script>

<template>
  <div
    v-if="visible.length"
    class="absolute inset-x-0 bottom-4 z-10 flex justify-center px-4 pointer-events-none"
    data-testid="caption-overlay"
  >
    <div class="flex max-w-3xl flex-col gap-2 rounded-2xl bg-black/60 px-4 py-2 text-center backdrop-blur">
      <div
        v-for="c in visible"
        :key="c.id"
        class="text-sm text-white break-words md:text-base"
        data-testid="caption-line"
      >
        <p :class="{ 'italic opacity-70': !c.isFinal }">
          <span v-for="(line, index) in splitForDisplay(c.text)" :key="index" class="block">{{ index === 0 ? `${c.name}: ` : '' }}{{ line }}</span>
        </p>
        <template v-if="c.isFinal && setting.captionTranslationEnabled">
          <span
            v-if="c.translations[setting.captionLanguage]"
            :key="setting.captionLanguage"
            class="mt-1.5 flex items-start gap-2 rounded-md border-l-2 border-sky-300/80 bg-sky-300/10 px-2.5 py-1.5 text-left text-xs leading-relaxed text-sky-100 md:text-sm"
            :data-testid="`caption-translation-${setting.captionLanguage}`"
          >
            <span class="shrink-0 rounded bg-sky-200/15 px-1.5 py-0.5 text-[0.65rem] font-semibold uppercase tracking-wide text-sky-200">{{ setting.captionLanguage }}</span>
            <span class="min-w-0 break-words">
              <span v-for="(line, index) in splitForDisplay(c.translations[setting.captionLanguage])" :key="index" class="block">{{ line }}</span>
            </span>
          </span>
        </template>
      </div>
    </div>
  </div>
</template>
