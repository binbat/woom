<script setup lang="ts">
import { computed, ref } from 'vue'
import { kickParticipant, muteAll, Participant, Stream } from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { getStorageStream } from '../lib/storage'
import { roomInfo, roomParticipants } from '../store/atoms'
import SvgAudio from './svg/audio.vue'
import SvgClose from './svg/close.vue'
import SvgVideo from './svg/video.vue'

const props = defineProps<{
  meetingId: string
  streams: Record<string, Stream>
}>()

const emit = defineEmits<{
  close: []
}>()

const localUserId = getStorageStream()
const actionError = ref<unknown>('')

const activeParticipants = computed(() =>
  roomParticipants.value
    .filter(p => !p.leaveAt)
    .slice()
    .sort((a, b) =>
      a.role === b.role ? a.joinAt - b.joinAt : a.role === 'owner' ? -1 : 1
    )
)

const isOwner = computed(() => roomInfo.value.owner === localUserId)

const presenceOf = (p: Participant): Stream | undefined =>
  props.streams[p.userId]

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
