<script setup lang="ts">
import { computed } from 'vue'
import type { MeetingRecord } from '../lib/api'
import { t } from '../lib/i18n'

interface TranscriptEntry {
  kind: 'chat' | 'caption'
  ts: number
  name: string
  text: string
}

const props = defineProps<{ record: MeetingRecord }>()

const entries = computed<TranscriptEntry[]>(() => {
  const chat = props.record.messages.map(message => ({
    kind: 'chat' as const,
    ts: message.ts,
    name: message.name,
    text: message.content,
  }))
  const captions = props.record.captions.map(caption => ({
    kind: 'caption' as const,
    ts: caption.ts,
    name: caption.name,
    text: caption.text,
  }))
  return [...chat, ...captions].sort((a, b) => a.ts - b.ts)
})
const startTs = computed(() => entries.value[0]?.ts ?? 0)

const formatOffset = (secs: number) => {
  const rounded = Math.round(secs)
  const mm = Math.floor(rounded / 60)
    .toString()
    .padStart(2, '0')
  const ss = (rounded % 60).toString().padStart(2, '0')
  return `${mm}:${ss}`
}
</script>

<template>
  <div class="max-h-96 overflow-y-auto rounded-xl bg-surface px-3 py-2 text-sm flex flex-col gap-1.5" data-testid="admin-transcript">
    <template v-if="entries.length">
      <p
        v-for="(entry, index) in entries"
        :key="`${entry.kind}:${entry.ts}:${index}`"
        class="text-foreground break-words whitespace-pre-wrap"
        data-testid="admin-transcript-entry"
      >
        <span class="text-xs text-muted font-mono" data-testid="admin-transcript-time">+{{ formatOffset(entry.ts - startTs) }}</span>
        <span
          class="mx-1.5 rounded px-1 py-0.5 text-[10px] uppercase tracking-wide"
          :class="entry.kind === 'chat' ? 'bg-control text-muted' : 'bg-indigo-500/20 text-accent'"
          data-testid="admin-transcript-kind"
        >{{ entry.kind === 'chat' ? t('chat_badge') : t('speech') }}</span>
        <span class="font-medium">{{ entry.name }}:</span>
        {{ entry.text }}
      </p>
    </template>
    <p v-else class="text-muted" data-testid="admin-transcript-empty">
      {{ t('no_transcript_or_chat') }}
    </p>
  </div>
</template>
