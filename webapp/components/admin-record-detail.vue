<script setup lang="ts">
import { ref } from 'vue'
import {
  ApiError,
  deleteAdminRecord,
  deleteAdminRecording,
  type MeetingRecord,
  type RecordingInfo,
} from '../lib/api'
import { type MessageKey, t } from '../lib/i18n'
import AdminRecordArtifacts from './admin-record-artifacts.vue'
import AdminReplay from './admin-replay.vue'
import MeetingUsage from './meeting-usage.vue'
import RecordingPlayback from './recording-playback.vue'
import Loading from './svg/loading.vue'

type Tab = 'transcript' | 'chat' | 'minutes' | 'recordings' | 'usage' | 'replay'

const props = defineProps<{
  record: MeetingRecord
}>()
const emit = defineEmits<{
  (e: 'auth-expired'): void
  (
    e: 'artifacts-generated',
    meetingNo: string,
    kind: 'minutes' | 'cleanup'
  ): void
  (e: 'deleted', meetingNo: string): void
  (e: 'recording-deleted', meetingNo: string, recordDir: string): void
  (e: 'updated', record: MeetingRecord): void
}>()

const tab = ref<Tab>('transcript')
const confirmDelete = ref('')
const deleting = ref(false)
const confirmDeleteRecording = ref('')
const deletingRecording = ref(false)

const tabs: { id: Tab; label: MessageKey }[] = [
  { id: 'transcript', label: 'transcript' },
  { id: 'chat', label: 'chat' },
  { id: 'minutes', label: 'minutes' },
  { id: 'recordings', label: 'recordings' },
  { id: 'usage', label: 'usage_title' },
  { id: 'replay', label: 'text_replay' },
]

const onTabKeydown = (event: KeyboardEvent, index: number) => {
  let next: number
  if (event.key === 'ArrowLeft') next = (index + tabs.length - 1) % tabs.length
  else if (event.key === 'ArrowRight') next = (index + 1) % tabs.length
  else if (event.key === 'Home') next = 0
  else if (event.key === 'End') next = tabs.length - 1
  else return
  event.preventDefault()
  tab.value = tabs[next].id
  const tablist = (event.currentTarget as HTMLElement).parentElement
  tablist?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus()
}

const handleAuth = (error: unknown): boolean => {
  if (error instanceof ApiError && error.status === 401) {
    emit('auth-expired')
    return true
  }
  return false
}

const removeRecording = async (recording: RecordingInfo) => {
  if (deletingRecording.value) return
  if (confirmDeleteRecording.value !== recording.recordDir) {
    confirmDeleteRecording.value = recording.recordDir
    return
  }
  deletingRecording.value = true
  try {
    await deleteAdminRecording(props.record.meetingNo, recording.recordDir)
    emit('recording-deleted', props.record.meetingNo, recording.recordDir)
  } catch (error) {
    if (handleAuth(error)) return
    if (error instanceof ApiError && error.status === 404) {
      emit('recording-deleted', props.record.meetingNo, recording.recordDir)
    }
  } finally {
    deletingRecording.value = false
    confirmDeleteRecording.value = ''
  }
}

const remove = async () => {
  const meetingNo = props.record.meetingNo
  if (deleting.value) return
  if (confirmDelete.value !== meetingNo) {
    confirmDelete.value = meetingNo
    return
  }
  deleting.value = true
  try {
    await deleteAdminRecord(meetingNo)
    emit('deleted', meetingNo)
  } catch (error) {
    if (handleAuth(error)) return
    if (error instanceof ApiError && error.status === 404) {
      emit('deleted', meetingNo)
    }
  } finally {
    deleting.value = false
    confirmDelete.value = ''
  }
}
</script>

<template>
  <div class="flex flex-col gap-3">
    <div class="flex flex-wrap gap-1" role="tablist">
      <button
        v-for="(item, index) in tabs"
        :id="`admin-tab-${record.meetingNo}-${item.id}`"
        :key="item.id"
        class="rounded-lg px-3 py-1.5 text-sm transition-colors"
        :class="tab === item.id ? 'bg-indigo-600 text-white' : 'bg-control text-muted hover:bg-control-hover'"
        :data-testid="`admin-tab-${item.id}`"
        role="tab"
        :aria-selected="tab === item.id"
        :tabindex="tab === item.id ? 0 : -1"
        @click="tab = item.id"
        @keydown="onTabKeydown($event, index)"
      >
        {{ t(item.label) }}
      </button>
    </div>

    <div
      role="tabpanel"
      :aria-labelledby="`admin-tab-${record.meetingNo}-${tab}`"
    >
      <div v-if="tab === 'transcript'" class="rounded-xl bg-surface px-3 py-2 text-sm flex flex-col gap-1" data-testid="admin-transcript">
        <template v-if="record.captions.length">
          <p v-for="caption in record.captions" :key="caption.id" class="text-foreground break-words whitespace-pre-wrap">{{ caption.name }}: {{ caption.text }}</p>
        </template>
        <p v-else class="text-muted">{{ t('no_transcript') }}</p>
      </div>

      <div v-else-if="tab === 'chat'" class="rounded-xl bg-surface px-3 py-2 text-sm flex flex-col gap-1" data-testid="admin-chat">
        <template v-if="record.messages.length">
          <p v-for="message in record.messages" :key="message.id" class="text-foreground break-words whitespace-pre-wrap">{{ message.name }}: {{ message.content }}</p>
        </template>
        <p v-else class="text-muted">{{ t('no_chat_messages') }}</p>
      </div>

      <AdminRecordArtifacts
        v-else-if="tab === 'minutes'"
        :record="record"
        @auth-expired="emit('auth-expired')"
        @generated="emit('artifacts-generated', record.meetingNo, $event)"
        @updated="emit('updated', $event)"
      />

      <RecordingPlayback
        v-else-if="tab === 'recordings'"
        :room-id="record.roomId"
        :meeting-no="record.meetingNo"
        :recordings="record.recordings"
        admin
        @auth-expired="emit('auth-expired')"
      >
        <template #actions="{ recording }">
          <button
            class="rounded-lg px-3 py-1 text-xs transition-colors"
            :class="confirmDeleteRecording === recording.recordDir ? 'bg-rose-700 text-white' : 'bg-control text-danger hover:bg-control-hover'"
            :disabled="deletingRecording"
            data-testid="admin-recording-delete"
            @click="removeRecording(recording)"
          >
            {{ confirmDeleteRecording === recording.recordDir ? t('confirm') : t('delete') }}
          </button>
        </template>
      </RecordingPlayback>

      <MeetingUsage
        v-else-if="tab === 'usage'"
        :room-id="record.roomId"
        :meeting-no="record.meetingNo"
        :collapsible="false"
        admin
      />
      <AdminReplay v-else-if="tab === 'replay'" :record="record" />
    </div>

    <div class="flex justify-end border-t border-line pt-3">
      <button
        class="rounded-lg px-3 py-1.5 text-sm transition-colors"
        :class="confirmDelete === record.meetingNo ? 'bg-rose-700 text-white' : 'bg-control text-danger hover:bg-control-hover'"
        :disabled="deleting"
        data-testid="admin-record-delete"
        @click="remove"
      >
        <Loading v-if="deleting && confirmDelete === record.meetingNo" />
        {{ confirmDelete === record.meetingNo ? t('confirm_delete') : t('delete_record') }}
      </button>
    </div>
  </div>
</template>
