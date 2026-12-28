<script setup lang="ts">
import { ref } from 'vue'
import {
  ApiError,
  createAdminCleanup,
  createAdminMinutes,
  defaultAiSelection,
  getAdminRecord,
  type MeetingRecord,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import RecordAiOptions from './record-ai-options.vue'
import Loading from './svg/loading.vue'

interface ArtifactState {
  loading: boolean
  hint: '' | 'disabled' | 'no-transcript'
  error: unknown
}

const props = defineProps<{
  record: MeetingRecord
}>()
const emit = defineEmits<{
  (e: 'auth-expired'): void
  (e: 'generated', kind: 'minutes' | 'cleanup'): void
  (e: 'updated', record: MeetingRecord): void
}>()

const recordModels = ref(defaultAiSelection())
const emptyArtifact = (): ArtifactState => ({
  loading: false,
  hint: '',
  error: '',
})
const minutesState = ref<ArtifactState>(emptyArtifact())
const cleanupState = ref<ArtifactState>(emptyArtifact())

const handleAuth = (error: unknown): boolean => {
  if (error instanceof ApiError && error.status === 401) {
    emit('auth-expired')
    return true
  }
  return false
}

const waitForArtifact = async (
  kind: 'minutes' | 'cleanup',
  previous: string,
  force: boolean
) => {
  for (let attempt = 0; attempt < 40; attempt += 1) {
    await new Promise(resolve => window.setTimeout(resolve, 750))
    const current = await getAdminRecord(props.record.meetingNo)
    const value =
      kind === 'minutes' ? current.minutes : current.polishedTranscript
    if (value && (!force || value !== previous)) {
      emit('updated', current)
      return
    }
  }
  throw new Error('artifact generation timed out')
}

const generate = async (kind: 'minutes' | 'cleanup') => {
  const record = props.record
  const state = kind === 'minutes' ? minutesState.value : cleanupState.value
  if (state.loading) return
  state.loading = true
  state.hint = ''
  state.error = ''
  const force =
    kind === 'minutes' ? !!record.minutes : !!record.polishedTranscript
  try {
    if (kind === 'minutes') {
      const res = await createAdminMinutes(
        record.meetingNo,
        force,
        recordModels.value.minutes
      )
      if (res.status === 'processing') {
        await waitForArtifact(kind, record.minutes, force)
      } else if (res.minutes !== undefined) {
        emit('updated', { ...record, minutes: res.minutes })
      }
    } else {
      const res = await createAdminCleanup(
        record.meetingNo,
        force,
        recordModels.value.cleanup
      )
      if (res.status === 'processing') {
        await waitForArtifact(kind, record.polishedTranscript, force)
      } else if (res.polishedTranscript !== undefined) {
        emit('updated', {
          ...record,
          polishedTranscript: res.polishedTranscript,
        })
      }
    }
    emit('generated', kind)
  } catch (error) {
    if (handleAuth(error)) return
    if (error instanceof ApiError && error.status === 404) {
      state.hint = 'disabled'
    } else if (error instanceof ApiError && error.status === 400) {
      state.hint = 'no-transcript'
    } else {
      state.error = error
    }
  } finally {
    state.loading = false
  }
}
</script>

<template>
  <div class="flex flex-col gap-3" data-testid="admin-minutes">
    <RecordAiOptions v-model="recordModels" admin />
    <div class="flex flex-wrap gap-2">
      <button
        class="btn-primary px-3 py-1.5 text-sm"
        :disabled="minutesState.loading"
        data-testid="admin-record-minutes"
        @click="generate('minutes')"
      >
        <Loading v-if="minutesState.loading" />
        {{ record.minutes ? t('regenerate_minutes') : t('generate_minutes') }}
      </button>
      <button
        class="btn-primary px-3 py-1.5 text-sm"
        :disabled="cleanupState.loading"
        data-testid="admin-record-cleanup"
        @click="generate('cleanup')"
      >
        <Loading v-if="cleanupState.loading" />
        {{ record.polishedTranscript ? t('re_polish_transcript') : t('polish_transcript') }}
      </button>
    </div>

    <p v-if="minutesState.hint === 'disabled'" class="text-xs text-muted" data-testid="admin-minutes-hint">
      {{ t('minutes_disabled') }}
    </p>
    <p v-else-if="minutesState.hint === 'no-transcript'" class="text-xs text-muted" data-testid="admin-minutes-hint">
      {{ t('minutes_no_transcript') }}
    </p>
    <p v-if="minutesState.error" class="text-xs text-danger" data-testid="admin-minutes-error">
      {{ errorText(minutesState.error) }}
    </p>
    <p v-if="record.minutes" class="rounded-xl bg-surface px-3 py-2 text-sm text-foreground break-words whitespace-pre-wrap" data-testid="admin-minutes-content">
      {{ record.minutes }}
    </p>

    <p v-if="cleanupState.hint === 'disabled'" class="text-xs text-muted" data-testid="admin-cleanup-hint">
      {{ t('cleanup_disabled') }}
    </p>
    <p v-else-if="cleanupState.hint === 'no-transcript'" class="text-xs text-muted" data-testid="admin-cleanup-hint">
      {{ t('cleanup_no_transcript') }}
    </p>
    <p v-if="cleanupState.error" class="text-xs text-danger" data-testid="admin-cleanup-error">
      {{ errorText(cleanupState.error) }}
    </p>
    <div v-if="record.polishedTranscript">
      <p class="mb-1 text-xs font-medium text-muted">{{ t('polished_transcript') }}</p>
      <p class="rounded-xl bg-surface px-3 py-2 text-sm text-foreground break-words whitespace-pre-wrap" data-testid="admin-cleanup-content">
        {{ record.polishedTranscript }}
      </p>
    </div>
    <p v-if="!record.minutes && !record.polishedTranscript" class="text-sm text-muted">
      {{ t('no_minutes_generated_yet') }}
    </p>
  </div>
</template>
