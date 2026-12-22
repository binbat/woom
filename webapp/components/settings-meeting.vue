<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import {
  ApiError,
  endMeeting,
  getRoom,
  patchRoom,
  setAsrKeywords,
  startAudioRecording,
  startMinutesRecording,
  startRecording,
  stopAudioRecording,
  stopMinutesRecording,
  stopRecording,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import {
  audioRecordingAt,
  joinedMeetingNo,
  meetingId,
  minutesRecordingAt,
  recordingAt,
  roomInfo,
  roomParticipants,
} from '../store/atoms'
import MeetingAiSettings from './meeting-ai-settings.vue'
import SettingItem from './setting-item.vue'
import SvgAudio from './svg/audio.vue'
import Loading from './svg/loading.vue'
import SvgMinutes from './svg/minutes.vue'

const emit = defineEmits<{
  close: []
}>()

const recordLoading = ref<'audio' | 'video' | 'minutes' | null>(null)
const recordError = ref<unknown>('')
const actionError = ref<unknown>('')

const keywords = ref('')
const generatedKeywords = ref<string[]>([])
const keywordSaving = ref(false)
const keywordLoading = ref(true)
const keywordSaved = ref(false)

const activeParticipants = computed(() =>
  roomParticipants.value.filter(p => !p.leaveAt)
)

const toggleRecording = async (mode: 'audio' | 'video' | 'minutes') => {
  if (recordLoading.value) return
  recordLoading.value = mode
  recordError.value = ''
  try {
    const active =
      mode === 'audio'
        ? audioRecordingAt.value
        : mode === 'minutes'
          ? minutesRecordingAt.value
          : recordingAt.value
    if (active) {
      if (mode === 'audio') await stopAudioRecording(meetingId.value)
      else if (mode === 'minutes') await stopMinutesRecording(meetingId.value)
      else await stopRecording(meetingId.value)
    } else {
      if (mode === 'audio') await startAudioRecording(meetingId.value)
      else if (mode === 'minutes') await startMinutesRecording(meetingId.value)
      else await startRecording(meetingId.value)
    }
  } catch (error) {
    recordError.value =
      error instanceof ApiError && error.status === 503
        ? t(
            mode === 'minutes' ? 'minutes_unavailable' : 'recording_unavailable'
          )
        : error
  } finally {
    recordLoading.value = null
  }
}

const onToggleLocked = async () => {
  actionError.value = ''
  try {
    await patchRoom(meetingId.value, { locked: !roomInfo.value.locked })
  } catch (error) {
    actionError.value = error
  }
}

const onChangePresenter = async (userId: string) => {
  actionError.value = ''
  try {
    await patchRoom(meetingId.value, { presenter: userId })
  } catch (error) {
    actionError.value = error
  }
}

const onEndMeeting = async () => {
  actionError.value = ''
  try {
    await endMeeting(meetingId.value)
    emit('close')
  } catch (error) {
    actionError.value = error
  }
}

onMounted(async () => {
  try {
    const detail = await getRoom(meetingId.value)
    if (detail.meeting?.meetingNo === joinedMeetingNo.value) {
      keywords.value = (detail.meeting.asrKeywords ?? []).join(', ')
      generatedKeywords.value = detail.meeting.generatedAsrKeywords ?? []
    }
  } catch {
    /* Room polling handles connectivity failures. */
  } finally {
    keywordLoading.value = false
  }
})

const saveKeywords = async () => {
  keywordSaving.value = true
  keywordSaved.value = false
  actionError.value = ''
  try {
    await setAsrKeywords(
      meetingId.value,
      joinedMeetingNo.value,
      keywords.value
        .split(/[,，\n]/u)
        .map(s => s.trim())
        .filter(Boolean)
    )
    keywordSaved.value = true
  } catch (error) {
    actionError.value = error
  } finally {
    keywordSaving.value = false
  }
}
</script>

<template>
  <div class="flex flex-col gap-5" data-testid="meeting-settings">
    <section aria-labelledby="recording-controls-title" data-testid="recording-controls">
      <h3 id="recording-controls-title" class="mb-2 px-3 text-xs font-semibold uppercase tracking-wider text-subtle">{{ t('recording_controls') }}</h3>
      <div class="space-y-1">
        <button class="meeting-menu-item" :aria-pressed="!!minutesRecordingAt" data-testid="toggle-minutes-record" :data-active="minutesRecordingAt ? 'true' : 'false'" :disabled="recordLoading !== null" @click="toggleRecording('minutes')">
          <Loading v-if="recordLoading === 'minutes'" />
          <SvgMinutes v-else :class="minutesRecordingAt ? 'text-rose-400' : ''" />
          <span class="flex-1">{{ t('record_minutes') }}</span>
          <span class="text-xs" :class="minutesRecordingAt ? 'text-danger' : 'text-subtle'">{{ minutesRecordingAt ? t('on') : t('off') }}</span>
        </button>
        <button class="meeting-menu-item" :aria-pressed="!!audioRecordingAt" data-testid="toggle-audio-record" :data-active="audioRecordingAt ? 'true' : 'false'" :disabled="recordLoading !== null" @click="toggleRecording('audio')">
          <Loading v-if="recordLoading === 'audio'" />
          <SvgAudio v-else :class="audioRecordingAt ? 'text-rose-400' : ''" />
          <span class="flex-1">{{ t('record_audio') }}</span>
          <span class="text-xs" :class="audioRecordingAt ? 'text-danger' : 'text-subtle'">{{ audioRecordingAt ? t('on') : t('off') }}</span>
        </button>
        <button class="meeting-menu-item" :aria-pressed="!!recordingAt" data-testid="toggle-record" :data-active="recordingAt ? 'true' : 'false'" :disabled="recordLoading !== null" @click="toggleRecording('video')">
          <Loading v-if="recordLoading === 'video'" />
          <svg v-else class="h-5 w-5" :class="recordingAt ? 'text-rose-400' : ''" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8" /></svg>
          <span class="flex-1">{{ t('record') }}</span>
          <span class="text-xs" :class="recordingAt ? 'text-danger' : 'text-subtle'">{{ recordingAt ? t('on') : t('off') }}</span>
        </button>
      </div>
      <p v-if="recordError" class="mt-2 px-3 text-xs text-danger" role="alert" data-testid="recording-error">{{ errorText(recordError) }}</p>
    </section>

    <section class="border-t border-line pt-4">
      <h3 class="mb-1 px-3 text-xs font-semibold uppercase tracking-wider text-subtle">{{ t('room_owner') }}</h3>
      <SettingItem :label="t('lock_meeting')" :tooltips="[t('locked_help')]">
        <button
          type="button"
          class="relative flex h-6 w-11 shrink-0 items-center rounded-full transition-colors duration-300"
          :class="roomInfo.locked ? 'bg-indigo-500' : 'bg-control-hover'"
          :aria-label="t('lock_meeting')"
          :aria-pressed="roomInfo.locked"
          data-testid="lock-meeting-toggle"
          @click="onToggleLocked"
        >
          <span
            class="h-4 w-5 transform rounded-full bg-white transition-transform duration-300"
            :class="roomInfo.locked ? 'translate-x-5' : 'translate-x-1'"
          />
        </button>
      </SettingItem>
      <SettingItem :label="t('presenter')" :tooltips="[t('presenter_help'), t('anyone_help')]">
        <select
          class="input-control max-w-full px-3 py-1.5 text-sm"
          :value="roomInfo.presenter"
          data-testid="presenter-select"
          @change="onChangePresenter(($event.target as HTMLSelectElement).value)"
        >
          <option value="">{{ t('anyone') }}</option>
          <option v-for="p in activeParticipants" :key="p.userId" :value="p.userId">{{ p.name }}</option>
        </select>
      </SettingItem>
      <SettingItem :label="t('end_meeting')" :tooltips="[t('end_meeting_help')]">
        <button
          type="button"
          class="px-3 py-1.5 rounded-lg bg-rose-600 text-white text-sm font-medium transition-colors hover:bg-rose-500"
          data-testid="end-meeting-btn"
          @click="onEndMeeting"
        >
          {{ t('end') }}
        </button>
      </SettingItem>
    </section>

    <section class="border-t border-line px-3 pt-4">
      <h3 class="mb-3 text-xs font-semibold uppercase tracking-wider text-subtle">{{ t('meeting_ai_settings') }}</h3>
      <MeetingAiSettings />
    </section>

    <section class="space-y-2 border-t border-line px-3 pt-4">
      <label class="block text-xs font-semibold uppercase tracking-wider text-subtle" for="asr-keywords">{{ t('asr_keywords') }}</label>
      <textarea
        id="asr-keywords"
        v-model="keywords"
        :disabled="keywordLoading"
        class="input-control w-full px-3 py-2 text-sm"
        rows="2"
        :placeholder="t('asr_keywords_hint')"
        data-testid="asr-keywords-input"
        @input="keywordSaved = false"
      />
      <p v-if="generatedKeywords.length" class="text-xs break-words text-muted">{{ t('asr_keywords_auto') }}: {{ generatedKeywords.join(', ') }}</p>
      <button
        type="button"
        class="btn-primary px-3 py-1.5 text-xs"
        :disabled="keywordSaving || keywordLoading"
        data-testid="asr-keywords-save"
        @click="saveKeywords"
      >
        {{ t(keywordSaved ? 'asr_keywords_saved' : 'asr_keywords_save') }}
      </button>
    </section>

    <p v-if="actionError" class="px-3 text-xs text-danger" role="alert">{{ errorText(actionError) }}</p>
  </div>
</template>
