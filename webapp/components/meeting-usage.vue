<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { getMeetingUsage, type UsageReport } from '../lib/api'
import { errorText, type MessageKey, t } from '../lib/i18n'

const props = defineProps<{
  roomId: string
  meetingNo: string
  admin?: boolean
}>()
const opened = ref(false)
const report = ref<UsageReport | null>(null)
const error = ref<unknown>('')
let generation = 0
let timer: ReturnType<typeof setTimeout> | undefined
const featureKeys: Record<string, MessageKey> = {
  media: 'usage_media',
  cascade: 'usage_cascade',
  turn: 'usage_turn',
  realtime_asr: 'usage_asr',
  caption_correction: 'usage_correction',
  transcription: 'usage_transcription',
  translation: 'usage_translation',
  minutes: 'usage_minutes',
  cleanup: 'usage_cleanup',
  keywords: 'usage_keywords',
}
const featureName = (feature: string) =>
  featureKeys[feature] ? t(featureKeys[feature]) : feature
const metricLabel = (metric: string) => {
  if (metric === 'audio.input.ms') return t('usage_audio_processed')
  if (metric === 'audio.submitted.ms') return t('usage_audio_submitted')
  if (metric === 'input.tokens') return t('usage_input_tokens')
  if (metric === 'input.cached.tokens') return t('usage_cached_tokens')
  if (metric === 'input.uncached.tokens') return t('usage_uncached_tokens')
  if (metric === 'input.audio.tokens') return t('usage_input_audio_tokens')
  if (metric === 'input.text.tokens') return t('usage_input_text_tokens')
  if (metric === 'output.tokens') return t('usage_output_tokens')
  if (metric === 'output.reasoning.tokens') return t('usage_reasoning_tokens')
  return metric
}
const metricValue = (metric: string, value: bigint) => {
  if (metric.endsWith('.ms')) {
    const seconds = Number(value) / 1000
    return `${seconds.toLocaleString(undefined, { maximumFractionDigits: 3 })} ${t('usage_seconds_unit')}`
  }
  if (metric.endsWith('.tokens')) {
    return `${value.toLocaleString()} ${t('usage_tokens_unit')}`
  }
  if (metric.endsWith('.bytes') || metric.endsWith('_bytes')) {
    return `${value.toLocaleString()} B`
  }
  if (metric.endsWith('.packets')) {
    return `${value.toLocaleString()} ${t('usage_packets_unit')}`
  }
  return value.toLocaleString()
}
const sourceKeys: Record<string, MessageKey> = {
  disabled: 'usage_source_disabled',
  unauthorized: 'usage_source_unauthorized',
  incomplete: 'usage_source_incomplete',
  stale: 'usage_source_stale',
  failed: 'usage_source_unavailable',
}
/** Why each unfinished source produced no numbers, one message per reason. */
const sourceIssues = computed(() => {
  const sources = report.value?.sources
  if (!sources) return []
  const entries = Object.values(sources)
  // Before the first collection round there are no health records at all:
  // that is not the same as a source being unavailable.
  if (!entries.length) return []
  const messages = new Set<string>()
  for (const status of entries) {
    if (status.available) continue
    messages.add(
      t(sourceKeys[status.reason ?? 'failed'] ?? 'usage_source_unavailable')
    )
  }
  return [...messages]
})
const incompleteText = computed(() => {
  if (!report.value) return ''
  const parts = []
  const incompleteRecords = records.value.filter(
    record => record.completeness !== 'complete'
  ).length
  if (incompleteRecords)
    parts.push(t('usage_incomplete_records', { count: incompleteRecords }))
  parts.push(...sourceIssues.value)
  return parts.join(' ')
})
const records = computed(() => report.value?.records ?? [])
const groups = computed(() => {
  const values = new Map<
    string,
    {
      feature: string
      model: string
      provider: string
      metrics: Record<string, bigint>
    }
  >()
  for (const record of records.value) {
    const key = `${record.feature}:${record.provider}:${record.model}`
    const group = values.get(key) ?? {
      feature: record.feature,
      model: record.model,
      provider: record.provider,
      metrics: {},
    }
    for (const [metric, quantity] of Object.entries(record.measurements))
      group.metrics[metric] = (group.metrics[metric] ?? 0n) + BigInt(quantity)
    values.set(key, group)
  }
  return [...values.entries()]
})
const participantGroups = computed(() => {
  const values = new Map<
    string,
    {
      participantId: string
      measurements: Record<string, bigint>
    }
  >()
  for (const record of records.value) {
    const participantId = record.context.participantId || ''
    const group = values.get(participantId) ?? {
      participantId,
      measurements: {},
    }
    for (const [metric, quantity] of Object.entries(record.measurements)) {
      group.measurements[metric] =
        (group.measurements[metric] ?? 0n) + BigInt(quantity)
    }
    values.set(participantId, group)
  }
  return [...values.values()].sort((a, b) =>
    a.participantId.localeCompare(b.participantId)
  )
})
const auditOpened = ref(false)
// Post-meeting tasks keep adding cost for a while, then a meeting's totals stop
// moving: poll fast at first and back off instead of polling every 5s forever.
const FAST_POLL_MS = 5000
const SLOW_POLL_MS = 60_000
const FAST_POLL_ROUNDS = 6
let rounds = 0
async function load(version: number) {
  try {
    const value = await getMeetingUsage(
      props.roomId,
      props.meetingNo,
      props.admin
    )
    if (version !== generation) return
    report.value = value
    error.value = ''
  } catch (e) {
    if (version !== generation) return
    error.value = e
  }
  if (version !== generation || !opened.value) return
  rounds += 1
  const slow =
    rounds >= FAST_POLL_ROUNDS || document.visibilityState === 'hidden'
  timer = setTimeout(
    () => void load(version),
    slow ? SLOW_POLL_MS : FAST_POLL_MS
  )
}
const refresh = () => {
  generation++
  clearTimeout(timer)
  void load(generation)
}
watch(
  () => [opened.value, props.roomId, props.meetingNo, props.admin] as const,
  () => {
    generation++
    clearTimeout(timer)
    rounds = 0
    report.value = null
    error.value = ''
    if (opened.value) void load(generation)
  }
)
onUnmounted(() => {
  generation++
  clearTimeout(timer)
})
</script>

<template>
  <details class="rounded-xl bg-control px-3 py-2 text-sm" data-testid="meeting-usage" @toggle="opened = ($event.target as HTMLDetailsElement).open">
    <summary class="cursor-pointer font-medium text-foreground" data-testid="usage-toggle">{{ t('usage_title') }}</summary>
    <p v-if="error" class="mt-2 text-danger" data-testid="usage-error">{{ errorText(error) }}</p>
    <div v-if="report" class="mt-2 flex flex-col gap-2">
      <div class="flex items-start justify-between gap-3">
        <p class="text-muted">{{ t('usage_units_note') }}</p>
        <button class="shrink-0 text-xs text-muted underline underline-offset-2" data-testid="usage-refresh" @click="refresh">{{ t('refresh') }}</button>
      </div>
      <p v-if="incompleteText" class="text-amber-600" data-testid="usage-incomplete">{{ incompleteText }}</p>
      <p v-if="!groups.length" class="text-muted" data-testid="usage-empty">{{ t('usage_empty') }}</p>
      <div v-for="[key, group] in groups" :key="key" class="flex flex-wrap justify-between gap-2 border-t border-line pt-2" data-testid="usage-feature">
        <span>{{ featureName(group.feature) }} · {{ group.model || group.provider }}</span>
        <span v-for="(quantity, metric) in group.metrics" :key="metric" class="text-xs text-muted">
          {{ metricLabel(metric) }} · {{ metricValue(metric, quantity) }}
        </span>
      </div>
      <details v-if="participantGroups.length" class="border-t border-line pt-2" data-testid="usage-participants">
        <summary class="cursor-pointer font-medium">{{ t('usage_participant') }}</summary>
        <div v-for="group in participantGroups" :key="group.participantId" class="border-t border-line py-2" data-testid="usage-participant-row">
          <p class="break-all text-xs text-muted">{{ group.participantId || t('usage_unattributed') }}</p>
          <p v-for="(quantity, metric) in group.measurements" :key="metric" class="text-xs">
            {{ metricLabel(metric) }} · {{ metricValue(metric, quantity) }}
          </p>
        </div>
      </details>
      <details data-testid="usage-audit" @toggle="auditOpened = ($event.target as HTMLDetailsElement).open">
      <summary class="cursor-pointer text-muted" data-testid="usage-audit-toggle">{{ t('usage_audit') }}</summary>
      <p v-if="records.length > 100" class="text-muted">{{ t('usage_audit_limit') }}</p>
      <template v-if="auditOpened">
      <details v-for="record in records.slice(0, 100)" :key="record.id" class="border-t border-line pt-2" data-testid="usage-record">
        <summary class="cursor-pointer" data-testid="usage-record-toggle">
          {{ featureName(record.feature) }} · {{ record.model || record.provider }}
          <span v-for="(quantity, metric) in record.measurements" :key="metric" class="ml-2 text-xs text-muted">
            {{ metricLabel(metric) }}: {{ metricValue(metric, BigInt(quantity)) }}
          </span>
        </summary>
        <p v-if="record.context.participantId" class="mt-1 break-all text-xs text-muted">{{ t('usage_participant') }}: {{ record.context.participantId }}</p>
        <p class="text-xs text-muted">{{ record.context.purpose }} · {{ record.status }} · {{ record.completeness }}</p>
        <dl class="mt-1 grid grid-cols-2 gap-x-3 text-xs">
          <template v-for="(quantity, metric) in record.measurements" :key="metric"><dt class="break-all text-muted">{{ metricLabel(metric) }}</dt><dd>{{ metricValue(metric, BigInt(quantity)) }}</dd></template>
        </dl>
        <p v-for="path in record.paths ?? []" :key="path.id" class="text-xs text-muted">
          ICE {{ path.localType }} / {{ path.remoteType }} · {{ path.protocol }} · ↓ {{ path.egressBytes.toLocaleString() }} B · ↑ {{ path.ingressBytes.toLocaleString() }} B
        </p>
      </details>
      </template>
      </details>
    </div>
  </details>
</template>
