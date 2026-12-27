<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { getMeetingUsage, type UsageReport } from '../lib/api'
import { errorText, type MessageKey, t } from '../lib/i18n'

const props = withDefaults(
  defineProps<{
    roomId: string
    meetingNo: string
    admin?: boolean
    collapsible?: boolean
  }>(),
  { collapsible: true }
)
const opened = ref(false)
const active = computed(() => props.collapsible === false || opened.value)
const report = ref<UsageReport | null>(null)
const error = ref<unknown>('')
const auditOpened = ref(false)
let generation = 0
let timer: ReturnType<typeof setTimeout> | undefined
const sourceKeys: Record<string, MessageKey> = {
  disabled: 'usage_source_disabled',
  unauthorized: 'usage_source_unauthorized',
  incomplete: 'usage_source_incomplete',
  stale: 'usage_source_stale',
  failed: 'usage_source_unavailable',
}
const featureKeys: Record<string, MessageKey> = {
  media: 'usage_feature_media',
  cascade: 'usage_feature_cascade',
  turn: 'usage_feature_turn',
  realtime_asr: 'usage_feature_realtime_asr',
  caption_correction: 'usage_feature_caption_correction',
  transcription: 'usage_feature_transcription',
  translation: 'usage_feature_translation',
  minutes: 'usage_feature_minutes',
  cleanup: 'usage_feature_cleanup',
  keywords: 'usage_feature_keywords',
  text: 'usage_feature_text',
}
const statusKeys: Record<string, MessageKey> = {
  active: 'usage_status_active',
  completed: 'usage_status_completed',
  interrupted: 'usage_status_interrupted',
  failed: 'usage_status_failed',
  closed: 'usage_status_closed',
  provider_reported: 'usage_status_provider_reported',
}
const completenessKeys: Record<string, MessageKey> = {
  complete: 'usage_completeness_complete',
  pending: 'usage_completeness_pending',
  incomplete: 'usage_completeness_incomplete',
}
const localized = (value: string, keys: Record<string, MessageKey>) =>
  keys[value] ? t(keys[value]) : value
const sourceIssues = computed(() => {
  const sources = report.value?.sources
  if (!sources) return []
  const entries = Object.values(sources)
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
  if (report.value.incompleteRecords) {
    parts.push(
      t('usage_incomplete_records', {
        count: report.value.incompleteRecords,
      })
    )
  }
  if (report.value.recordsTruncated) {
    parts.push(t('usage_records_truncated'))
  }
  parts.push(...sourceIssues.value)
  return parts.join(' ')
})
const formatExactBytes = (value: string) =>
  `${BigInt(value).toLocaleString()} B`
const formatBytes = (value: string) => {
  const bytes = BigInt(value)
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB']
  let unit = 0
  let divisor = 1n
  while (unit + 1 < units.length && bytes >= divisor * 1024n) {
    divisor *= 1024n
    unit += 1
  }
  if (unit === 0) return formatExactBytes(value)
  const rounded = (bytes * 100n + divisor / 2n) / divisor
  const whole = rounded / 100n
  const fraction = (rounded % 100n)
    .toString()
    .padStart(2, '0')
    .replace(/0+$/, '')
  return `${whole.toLocaleString()}${fraction ? `.${fraction}` : ''} ${units[unit]}`
}
const formatTokens = (value: string) =>
  `${BigInt(value).toLocaleString()} ${t('usage_tokens_unit')}`
const formatDuration = (value: string) => {
  const milliseconds = BigInt(value)
  const seconds = milliseconds / 1000n
  const fraction = (milliseconds % 1000n)
    .toString()
    .padStart(3, '0')
    .replace(/0+$/, '')
  return `${seconds.toLocaleString()}${fraction ? `.${fraction}` : ''} ${t('usage_seconds_unit')}`
}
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
  if (version !== generation || !active.value) return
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
  rounds = 0
  void load(generation)
}
watch(
  () => [active.value, props.roomId, props.meetingNo, props.admin] as const,
  () => {
    generation++
    clearTimeout(timer)
    rounds = 0
    report.value = null
    error.value = ''
    if (active.value) void load(generation)
  },
  { immediate: true }
)
const updateOpened = (event: Event) => {
  if (props.collapsible !== false) {
    opened.value = (event.target as HTMLDetailsElement).open
  }
}
onUnmounted(() => {
  generation++
  clearTimeout(timer)
})
</script>

<template>
  <component
    :is="collapsible === false ? 'section' : 'details'"
    class="rounded-xl bg-control px-3 py-2 text-sm"
    data-testid="meeting-usage"
    @toggle="updateOpened"
  >
    <summary v-if="collapsible !== false" class="cursor-pointer font-medium text-foreground" data-testid="usage-toggle">{{ t('usage_title') }}</summary>
    <h3 v-else class="font-medium text-foreground">{{ t('usage_title') }}</h3>
    <p v-if="error" class="mt-2 text-danger" data-testid="usage-error">{{ errorText(error) }}</p>
    <div v-if="report" class="mt-2 flex flex-col gap-3">
      <div class="flex items-start justify-between gap-3">
        <p class="text-muted">{{ t('usage_units_note') }}</p>
        <button class="icon-btn h-8 w-auto shrink-0 px-2.5 text-xs" data-testid="usage-refresh" @click="refresh">{{ t('refresh') }}</button>
      </div>
      <p v-if="incompleteText" class="text-amber-600" data-testid="usage-incomplete">{{ incompleteText }}</p>
      <p v-if="!report.recordCount" class="text-muted" data-testid="usage-empty">{{ t('usage_empty') }}</p>
      <div v-else class="grid gap-2 sm:grid-cols-2">
        <section class="rounded-lg border border-line p-3" data-testid="usage-traffic">
          <h3 class="text-xs text-muted">{{ t('usage_traffic') }}</h3>
          <p class="mt-1 text-lg font-semibold">{{ formatBytes(report.traffic.totalBytes) }}</p>
          <p class="text-xs text-muted">{{ formatExactBytes(report.traffic.totalBytes) }}</p>
          <div class="mt-2 flex flex-col text-xs">
            <span>{{ t('usage_ingress') }} · {{ formatExactBytes(report.traffic.ingressBytes) }}</span>
            <span>{{ t('usage_egress') }} · {{ formatExactBytes(report.traffic.egressBytes) }}</span>
          </div>
        </section>
        <section class="rounded-lg border border-line p-3" data-testid="usage-tokens">
          <h3 class="text-xs text-muted">{{ t('usage_tokens') }}</h3>
          <p class="mt-1 text-lg font-semibold">{{ formatTokens(report.tokens.total) }}</p>
          <div class="mt-2 flex flex-col text-xs">
            <span>{{ t('usage_input_tokens') }} · {{ formatTokens(report.tokens.input) }}</span>
            <span>{{ t('usage_output_tokens') }} · {{ formatTokens(report.tokens.output) }}</span>
            <span>{{ t('usage_cached_tokens') }} · {{ formatTokens(report.tokens.cachedInput) }}</span>
            <span>{{ t('usage_uncached_tokens') }} · {{ formatTokens(report.tokens.uncachedInput) }}</span>
          </div>
        </section>
        <section class="rounded-lg border border-line p-3" data-testid="usage-realtime-captions">
          <h3 class="text-xs text-muted">{{ t('usage_realtime_captions') }}</h3>
          <p class="mt-1 text-lg font-semibold">{{ formatDuration(report.realtimeCaptions.activeMs) }}</p>
          <p class="mt-2 text-xs">{{ t('usage_caption_sessions', { count: report.realtimeCaptions.sessions }) }}</p>
          <p v-if="report.realtimeCaptions.activeSessions" class="text-xs text-muted">{{ t('usage_active_caption_sessions', { count: report.realtimeCaptions.activeSessions }) }}</p>
        </section>
        <section class="rounded-lg border border-line p-3" data-testid="usage-asr">
          <h3 class="text-xs text-muted">{{ t('usage_asr_duration') }}</h3>
          <p class="mt-1 text-lg font-semibold">{{ formatDuration(report.asr.processedAudioMs) }}</p>
          <p class="mt-2 text-xs">{{ t('usage_audio_submitted') }} · {{ formatDuration(report.asr.submittedAudioMs) }}</p>
        </section>
      </div>
      <details data-testid="usage-audit" @toggle="auditOpened = ($event.target as HTMLDetailsElement).open">
        <summary class="cursor-pointer text-muted" data-testid="usage-audit-toggle">{{ t('usage_audit') }}</summary>
        <template v-if="auditOpened">
          <p v-if="report.recordCount > report.attempts.length" class="text-muted" data-testid="usage-audit-limit">
            {{ t('usage_audit_limit', { count: report.attempts.length }) }}
          </p>
          <div v-for="attempt in report.attempts" :key="attempt.id" class="border-t border-line py-2 text-xs" data-testid="usage-attempt">
            <p class="break-all">{{ localized(attempt.feature, featureKeys) }} · {{ attempt.model || attempt.provider }}</p>
            <p class="text-muted">{{ localized(attempt.status, statusKeys) }} · {{ localized(attempt.completeness, completenessKeys) }}</p>
          </div>
        </template>
      </details>
      <details v-if="report.participants.length" class="border-t border-line pt-2" data-testid="usage-participants">
        <summary class="cursor-pointer font-medium">{{ t('usage_participant') }}</summary>
        <div v-for="participant in report.participants" :key="participant.participantId" class="border-t border-line py-2" data-testid="usage-participant-row">
          <p class="break-all text-xs text-muted">{{ participant.participantId || t('usage_unattributed') }}</p>
          <dl class="mt-1 grid grid-cols-2 gap-2 text-xs">
            <div><dt class="text-muted">{{ t('usage_traffic') }}</dt><dd>{{ formatExactBytes(participant.traffic.totalBytes) }}</dd></div>
            <div><dt class="text-muted">{{ t('usage_tokens') }}</dt><dd>{{ formatTokens(participant.tokens.total) }}</dd></div>
            <div><dt class="text-muted">{{ t('usage_realtime_captions') }}</dt><dd>{{ formatDuration(participant.realtimeCaptions.activeMs) }}</dd></div>
            <div><dt class="text-muted">{{ t('usage_asr_duration') }}</dt><dd>{{ formatDuration(participant.asr.processedAudioMs) }}</dd></div>
          </dl>
        </div>
      </details>
    </div>
  </component>
</template>
