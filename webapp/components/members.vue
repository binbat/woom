<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import {
  getRoom,
  kickParticipant,
  muteAll,
  Participant,
  Stream,
  setAsrKeywords,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { getStorageUserId } from '../lib/storage'
import { joinedMeetingNo, roomInfo, roomParticipants } from '../store/atoms'
import MeetingAiSettings from './meeting-ai-settings.vue'
import SvgAudio from './svg/audio.vue'
import SvgChevron from './svg/chevron.vue'
import SvgClose from './svg/close.vue'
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
  <div class="flex flex-col w-full h-full bg-surface border border-line rounded-2xl overflow-hidden max-md:border-0 max-md:rounded-none" data-testid="members-dialog">
    <div class="flex items-center justify-between px-4 py-2 border-b border-line md:py-3">
      <h3 class="text-sm font-semibold text-foreground">{{ t('member_count', { count: activeParticipants.length }) }}</h3>
      <button
        class="inline-grid place-items-center w-11 h-11 rounded-lg bg-transparent text-muted transition-colors hover:bg-control-hover hover:text-heading md:w-8 md:h-8"
        :aria-label="t('close_members')"
        data-testid="members-close"
        @click="emit('close')"
      >
        <SvgClose />
      </button>
    </div>

    <div v-if="isOwner" class="px-3 py-2 border-b border-line">
      <button class="w-full px-3 py-1.5 rounded-lg bg-control text-sm text-foreground transition-colors hover:bg-control-hover" data-testid="mute-all" @click="onMuteAll">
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
      <p v-if="generatedKeywords.length" class="text-xs text-muted">{{ t('asr_keywords_auto') }}: {{ generatedKeywords.join(', ') }}</p>
      <button class="btn-primary px-3 py-1 text-xs" :disabled="keywordSaving || keywordLoading" data-testid="asr-keywords-save" @click="saveKeywords">{{ t(keywordSaved ? 'asr_keywords_saved' : 'asr_keywords_save') }}</button>
    </div>
    <p v-if="actionError" class="text-xs text-danger px-3 py-1">{{ errorText(actionError) }}</p>

    <div class="flex-1 min-h-0 overflow-y-auto px-2 py-2 space-y-1" data-testid="members-list">
      <div
        v-for="p in activeParticipants"
        :key="p.userId"
        class="flex items-center gap-2.5 px-2 py-1.5 rounded-xl hover:bg-control-hover"
        data-testid="member-row"
      >
        <span class="shrink-0 inline-grid place-items-center w-8 h-8 rounded-full bg-indigo-600/70 text-white text-sm font-semibold">
          {{ (p.name || '?').charAt(0).toUpperCase() }}
        </span>
        <div class="flex-1 min-w-0">
          <p class="text-sm text-foreground truncate">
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
          class="shrink-0 bg-transparent px-2 py-1 rounded-lg text-xs text-danger transition-colors hover:bg-rose-500/20"
          data-testid="member-kick"
          @click="onKick(p.userId)"
        >
          {{ t('remove') }}
        </button>
      </div>
    </div>
  </div>
</template>
