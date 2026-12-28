<script setup lang="ts">
import { onMounted, ref } from 'vue'
import {
  type AdminRecordSummary,
  ApiError,
  getAdminRecord,
  getAdminRecords,
  type MeetingRecord,
} from '../lib/api'
import {
  errorText,
  formatDate,
  formatDuration as localizedDuration,
  t,
} from '../lib/i18n'
import AdminRecordDetail from './admin-record-detail.vue'
import Loading from './svg/loading.vue'

const emit = defineEmits<(e: 'auth-expired') => void>()

const summaries = ref<AdminRecordSummary[]>([])
const loading = ref(true)
const loadError = ref<unknown>('')
const expanded = ref('')
const detail = ref<MeetingRecord | null>(null)
const detailLoading = ref(false)
const detailError = ref<unknown>('')
let detailGeneration = 0

const handleAuth = (error: unknown): boolean => {
  if (error instanceof ApiError && error.status === 401) {
    emit('auth-expired')
    return true
  }
  return false
}

const load = async () => {
  loading.value = true
  loadError.value = ''
  try {
    summaries.value = await getAdminRecords()
  } catch (error) {
    if (handleAuth(error)) return
    loadError.value = error
  } finally {
    loading.value = false
  }
}

const toggle = async (meetingNo: string) => {
  if (expanded.value === meetingNo) {
    detailGeneration += 1
    expanded.value = ''
    detail.value = null
    return
  }
  const generation = ++detailGeneration
  expanded.value = meetingNo
  detail.value = null
  detailError.value = ''
  detailLoading.value = true
  try {
    const record = await getAdminRecord(meetingNo)
    if (generation === detailGeneration) detail.value = record
  } catch (error) {
    if (generation !== detailGeneration || handleAuth(error)) return
    detailError.value = error
  } finally {
    if (generation === detailGeneration) detailLoading.value = false
  }
}

const removeDeleted = (meetingNo: string) => {
  detailGeneration += 1
  summaries.value = summaries.value.filter(item => item.meetingNo !== meetingNo)
  expanded.value = ''
  detail.value = null
}

const updateDetail = (record: MeetingRecord) => {
  if (expanded.value === record.meetingNo) detail.value = record
}

const updateArtifacts = (meetingNo: string, kind: 'minutes' | 'cleanup') => {
  const summary = summaries.value.find(item => item.meetingNo === meetingNo)
  if (!summary) return
  if (kind === 'minutes') summary.hasMinutes = true
  else summary.hasPolishedTranscript = true
}

const updateRecordingDeleted = (meetingNo: string, recordDir: string) => {
  const record = detail.value
  if (!record || record.meetingNo !== meetingNo) return
  const recordings = record.recordings.filter(
    item => item.recordDir !== recordDir
  )
  detail.value = { ...record, recordings }
  const summary = summaries.value.find(item => item.meetingNo === meetingNo)
  if (summary) summary.recordingCount = recordings.length
}

const formatStart = (secs: number) => formatDate(secs)
const formatDuration = (summary: AdminRecordSummary) =>
  localizedDuration(summary.endedAt - summary.startedAt)

onMounted(load)
</script>

<template>
  <section class="panel w-full p-6 sm:p-8 flex flex-col gap-4" data-testid="admin-records">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <h2 class="text-lg font-semibold text-heading">{{ t('meeting_records') }}</h2>
      <button
        class="icon-btn w-auto px-3 h-9 text-sm"
        :disabled="loading"
        data-testid="admin-records-refresh"
        @click="load"
      >
        <Loading v-if="loading" />
        {{ t('refresh') }}
      </button>
    </div>

    <p v-if="loadError" class="text-sm text-danger" data-testid="admin-records-error">
      {{ errorText(loadError) }}
    </p>
    <p
      v-else-if="!loading && !summaries.length"
      class="text-sm text-muted"
      data-testid="admin-records-empty"
    >
      {{ t('no_meeting_records_yet') }}
    </p>

    <ul class="flex flex-col gap-2">
      <li
        v-for="summary in summaries"
        :key="summary.meetingNo"
        class="rounded-2xl bg-control ring-1 ring-line px-4 py-3"
        data-testid="admin-record-item"
      >
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div class="min-w-0">
            <p class="text-sm font-medium text-foreground">
              {{ formatStart(summary.startedAt) }}
              <span class="ml-2 font-mono text-xs text-muted">{{ summary.roomId }}</span>
              <span v-if="summary.roomTopic" class="ml-1 text-xs text-muted">· {{ summary.roomTopic }}</span>
            </p>
            <p class="mt-0.5 text-xs text-muted">
              {{ formatDuration(summary) }} · {{ t('record_summary', { participants: summary.participantCount, messages: summary.messageCount, captions: summary.captionCount }) }}
              <span v-if="summary.recordingCount" class="ml-1 rounded bg-control px-1.5 py-0.5 text-accent">{{ t('recording_count', { count: summary.recordingCount }) }}</span>
              <span v-if="summary.hasMinutes" class="ml-1 rounded bg-control px-1.5 py-0.5 text-success">{{ t('minutes_badge') }}</span>
              <span v-if="summary.hasPolishedTranscript" class="ml-1 rounded bg-control px-1.5 py-0.5 text-success">{{ t('polished_badge') }}</span>
            </p>
          </div>
          <button
            class="icon-btn w-9 h-9 shrink-0"
            :aria-expanded="expanded === summary.meetingNo"
            :aria-label="t('toggle_record_detail')"
            data-testid="admin-record-expand"
            @click="toggle(summary.meetingNo)"
          >
            <svg class="h-4 w-4 transition-transform" :class="{ 'rotate-180': expanded === summary.meetingNo }" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6" /></svg>
          </button>
        </div>

        <div v-if="expanded === summary.meetingNo" class="mt-3 flex flex-col gap-3 border-t border-line pt-3">
          <p v-if="detailLoading" class="text-sm text-muted"><Loading /></p>
          <p v-else-if="detailError" class="text-sm text-danger" data-testid="admin-detail-error">{{ errorText(detailError) }}</p>
          <AdminRecordDetail
            v-else-if="detail"
            :key="detail.meetingNo"
            :record="detail"
            @artifacts-generated="updateArtifacts"
            @auth-expired="emit('auth-expired')"
            @deleted="removeDeleted"
            @recording-deleted="updateRecordingDeleted"
            @updated="updateDetail"
          />
        </div>
      </li>
    </ul>
  </section>
</template>
