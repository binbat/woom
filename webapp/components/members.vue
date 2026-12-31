<script setup lang="ts">
import { computed, ref } from 'vue'
import { kickParticipant, muteAll, Participant, Stream } from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { getStorageUserId } from '../lib/storage'
import { roomInfo, roomParticipants } from '../store/atoms'
import Avatar from './avatar.vue'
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

const localUserId = getStorageUserId()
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

const presenceOf = (p: Participant) => {
  const entries = Object.entries(props.streams).filter(([id, s]) =>
    s.userId ? s.userId === p.userId : id === p.userId
  )
  if (!entries.length) return undefined
  return {
    audio: entries.some(([, s]) => s.audioStartedAt > 0),
    video: entries.some(
      ([, s]) => s.videoStartedAt > 0 && s.screenStartedAt === 0
    ),
    screen: entries.some(([, s]) => s.screenStartedAt > 0),
    avatar: entries.find(([, s]) => s.avatar)?.[1].avatar,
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
      <div v-if="isOwner" class="border-b border-line px-3 py-2">
        <button class="w-full rounded-lg bg-control px-3 py-1.5 text-sm text-foreground transition-colors hover:bg-control-hover" data-testid="mute-all" @click="onMuteAll">
          {{ t('mute_all') }}
        </button>
      </div>
      <p v-if="actionError" class="px-3 py-1 text-xs text-danger">{{ errorText(actionError) }}</p>

      <div class="space-y-1 px-2 py-2" data-testid="members-list">
        <div
          v-for="p in activeParticipants"
          :key="p.userId"
          class="flex items-center gap-2.5 rounded-xl px-2 py-1.5 hover:bg-control-hover"
          data-testid="member-row"
        >
          <Avatar
            :name="p.name"
            :avatar="presenceOf(p)?.avatar"
            class="h-8 w-8 shrink-0 bg-indigo-600/70 text-sm font-semibold text-white"
          />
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
