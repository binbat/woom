<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import {
  ApiError,
  getRoom,
  kickParticipant,
  muteAll,
  Participant,
  Stream,
  setAsrKeywords,
  startAudioRecording,
  startMinutesRecording,
  startRecording,
  stopAudioRecording,
  stopMinutesRecording,
  stopRecording,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { getStorageUserId } from '../lib/storage'
import {
  audioRecordingAt,
  joinedMeetingNo,
  minutesRecordingAt,
  recordingAt,
  roomInfo,
  roomParticipants,
} from '../store/atoms'
import MeetingAiSettings from './meeting-ai-settings.vue'
import SvgAudio from './svg/audio.vue'
import SvgChevron from './svg/chevron.vue'
import SvgClose from './svg/close.vue'
import Loading from './svg/loading.vue'
import SvgMinutes from './svg/minutes.vue'
import SvgVideo from './svg/video.vue'

const props = defineProps<{
  meetingId: string
  streams: Record<string, Stream>
}>()

const emit = defineEmits<{
  close: []
}>()

const localUserId = getStorageUserId()
const actionError = ref<unknown>('')
const keywords = ref('')
const generatedKeywords = ref<string[]>([])
const keywordSaving = ref(false)
const keywordLoading = ref(true)
const keywordSaved = ref(false)
const meetingAiOpen = ref(false)
onMounted(async () => {
  try {
    const detail = await getRoom(props.meetingId)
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
      props.meetingId,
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

const activeParticipants = computed(() =>
  roomParticipants.value
    .filter(p => !p.leaveAt)
    .slice()
    .sort((a, b) =>
      a.role === b.role ? a.joinAt - b.joinAt : a.role === 'owner' ? -1 : 1
    )
)

const isOwner = computed(() => roomInfo.value.owner === localUserId)
const recordLoading = ref<'audio' | 'video' | 'minutes' | null>(null)
const recordError = ref<unknown>('')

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
      if (mode === 'audio') await stopAudioRecording(props.meetingId)
      else if (mode === 'minutes') await stopMinutesRecording(props.meetingId)
      else await stopRecording(props.meetingId)
    } else {
      if (mode === 'audio') await startAudioRecording(props.meetingId)
      else if (mode === 'minutes') await startMinutesRecording(props.meetingId)
      else await startRecording(props.meetingId)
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

const presenceOf = (p: Participant): Partial<Stream> | undefined => {
  const entries = Object.entries(props.streams).filter(([id, s]) =>
    s.userId ? s.userId === p.userId : id === p.userId
  )
  if (!entries.length) return undefined
  return {
    audio: entries.some(([, s]) => s.audio),
    video: entries.some(([, s]) => s.video),
    screen: entries.some(([, s]) => s.screen),
  }
}

const onMuteAll = async () => {
  actionError.value = ''
  try {
    await muteAll(props.meetingId)
  } catch (e) {
    actionError.value = e
  }
}

const onKick = async (userId: string) => {
  actionError.value = ''
  try {
    await kickParticipant(props.meetingId, userId)
  } catch (e) {
    actionError.value = e
  }
}
</script>

<template>
  <div class="flex h-full w-full flex-col overflow-hidden rounded-2xl border border-line bg-surface max-lg:rounded-none max-lg:border-0" data-testid="members-dialog">
    <div class="flex shrink-0 items-center justify-between border-b border-line px-4 py-2 lg:py-3">
      <h3 class="text-sm font-semibold text-foreground">{{ t('member_count', { count: activeParticipants.length }) }}</h3>
      <button
        class="inline-grid h-11 w-11 place-items-center rounded-lg bg-transparent text-muted transition-colors hover:bg-control-hover hover:text-heading lg:h-8 lg:w-8"
        :aria-label="t('close_members')"
        data-testid="members-close"
        @click="emit('close')"
      >
        <SvgClose />
      </button>
    </div>

    <div class="min-h-0 flex-1 overflow-y-auto" data-testid="members-content">
      <section v-if="isOwner" class="border-b border-line px-3 py-3" aria-labelledby="recording-controls-title" data-testid="recording-controls">
        <h3 id="recording-controls-title" class="text-xs font-semibold uppercase tracking-wider text-subtle">{{ t('recording_controls') }}</h3>
        <div class="mt-2 space-y-1">
          <button class="meeting-menu-item" :aria-pressed="!!minutesRecordingAt" data-testid="toggle-minutes-record" :data-active="minutesRecordingAt ? 'true' : 'false'" :disabled="recordLoading !== null" @click="toggleRecording('minutes')">
            <Loading v-if="recordLoading === 'minutes'" />
            <SvgMinutes v-else :class="minutesRecordingAt ? 'text-rose-400' : ''" />
            <span class="flex-1">{{ minutesRecordingAt ? t('stop_minutes_recording') : t('record_minutes') }}</span>
            <span class="text-xs" :class="minutesRecordingAt ? 'text-danger' : 'text-subtle'">{{ minutesRecordingAt ? t('on') : t('off') }}</span>
          </button>
          <button class="meeting-menu-item" :aria-pressed="!!audioRecordingAt" data-testid="toggle-audio-record" :data-active="audioRecordingAt ? 'true' : 'false'" :disabled="recordLoading !== null" @click="toggleRecording('audio')">
            <Loading v-if="recordLoading === 'audio'" />
            <SvgAudio v-else :class="audioRecordingAt ? 'text-rose-400' : ''" />
            <span class="flex-1">{{ audioRecordingAt ? t('stop_audio_recording') : t('record_audio') }}</span>
            <span class="text-xs" :class="audioRecordingAt ? 'text-danger' : 'text-subtle'">{{ audioRecordingAt ? t('on') : t('off') }}</span>
          </button>
          <button class="meeting-menu-item" :aria-pressed="!!recordingAt" data-testid="toggle-record" :data-active="recordingAt ? 'true' : 'false'" :disabled="recordLoading !== null" @click="toggleRecording('video')">
            <Loading v-if="recordLoading === 'video'" />
            <svg v-else class="h-5 w-5" :class="recordingAt ? 'text-rose-400' : ''" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8" /></svg>
            <span class="flex-1">{{ recordingAt ? t('stop_recording') : t('record') }}</span>
            <span class="text-xs" :class="recordingAt ? 'text-danger' : 'text-subtle'">{{ recordingAt ? t('on') : t('off') }}</span>
          </button>
        </div>
        <p v-if="recordError" class="mt-2 text-xs text-danger" role="alert" data-testid="recording-error">{{ errorText(recordError) }}</p>
      </section>
      <div v-if="isOwner" class="border-b border-line px-3 py-2">
        <button class="w-full rounded-lg bg-control px-3 py-1.5 text-sm text-foreground transition-colors hover:bg-control-hover" data-testid="mute-all" @click="onMuteAll">
          {{ t('mute_all') }}
        </button>
      </div>
      <div v-if="isOwner" class="border-b border-line px-3 py-2">
        <button
          class="flex w-full items-center justify-between rounded-lg bg-control px-3 py-2 text-left text-sm text-foreground transition-colors hover:bg-control-hover"
          :aria-expanded="meetingAiOpen"
          aria-controls="members-meeting-ai"
          data-testid="members-meeting-ai-toggle"
          @click="meetingAiOpen = !meetingAiOpen"
        >
          <span>{{ t('meeting_ai_settings') }}</span>
          <SvgChevron class="size-4 text-muted transition-transform" :class="{ 'rotate-180': meetingAiOpen }" />
        </button>
        <div v-if="meetingAiOpen" id="members-meeting-ai" class="mt-3 rounded-xl border border-line bg-surface p-3" data-testid="members-meeting-ai">
          <MeetingAiSettings />
        </div>
      </div>
      <div v-if="isOwner" class="space-y-2 border-b border-line px-3 py-2">
        <label class="block text-xs text-muted" for="asr-keywords">{{ t('asr_keywords') }}</label>
        <textarea id="asr-keywords" v-model="keywords" :disabled="keywordLoading" class="input-control w-full px-2 py-1 text-sm" rows="2" :placeholder="t('asr_keywords_hint')" data-testid="asr-keywords-input" @input="keywordSaved = false" />
        <p v-if="generatedKeywords.length" class="text-xs break-words text-muted">{{ t('asr_keywords_auto') }}: {{ generatedKeywords.join(', ') }}</p>
        <button class="btn-primary px-3 py-1 text-xs" :disabled="keywordSaving || keywordLoading" data-testid="asr-keywords-save" @click="saveKeywords">{{ t(keywordSaved ? 'asr_keywords_saved' : 'asr_keywords_save') }}</button>
      </div>
      <p v-if="actionError" class="px-3 py-1 text-xs text-danger">{{ errorText(actionError) }}</p>

      <div class="space-y-1 px-2 py-2" data-testid="members-list">
        <div
          v-for="p in activeParticipants"
          :key="p.userId"
          class="flex items-center gap-2.5 rounded-xl px-2 py-1.5 hover:bg-control-hover"
          data-testid="member-row"
        >
          <span class="inline-grid h-8 w-8 shrink-0 place-items-center rounded-full bg-indigo-600/70 text-sm font-semibold text-white">
            {{ (p.name || '?').charAt(0).toUpperCase() }}
          </span>
          <div class="min-w-0 flex-1">
            <p class="truncate text-sm text-foreground">
              {{ p.name }}<span v-if="p.userId === localUserId" class="text-subtle"> {{ t('me_suffix') }}</span>
            </p>
            <p v-if="p.role === 'owner'" class="text-[10px] text-warning" data-testid="member-owner-badge">{{ t('owner') }}</p>
          </div>
          <span class="shrink-0" :class="presenceOf(p)?.audio ? 'text-success' : 'text-disabled'" :data-testid="presenceOf(p)?.audio ? 'member-mic-on' : 'member-mic-off'">
            <SvgAudio />
          </span>
          <span class="shrink-0" :class="presenceOf(p)?.video ? 'text-success' : 'text-disabled'">
            <SvgVideo />
          </span>
          <button
            v-if="isOwner && p.userId !== localUserId"
            class="shrink-0 rounded-lg bg-transparent px-2 py-1 text-xs text-danger transition-colors hover:bg-rose-500/20"
            data-testid="member-kick"
            @click="onKick(p.userId)"
          >
            {{ t('remove') }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
