<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue'
import { joinMeeting, setPresence } from '../lib/api'
import { authState, ensureAuth, isAuthRedirectError } from '../lib/auth'
import { errorText, t } from '../lib/i18n'
import { log, setLogMeeting } from '../lib/log'
import {
  getStorageName,
  getStorageUserId,
  setStorageName,
} from '../lib/storage'
import {
  meetingId as activeMeetingId,
  joinedMeetingNo,
  joinPassword,
  localStreamId,
  meetingJoined,
  recordsRoomId,
} from '../store/atoms'
import DeviceBar from './device.vue'
import MicTest from './mic-test.vue'
import Player from './player/player.vue'
import Loading from './svg/loading.vue'
import useWhipClient from './use/whip'

const props = defineProps<{ meetingId: string }>()

const loading = ref<boolean>(false)
const joinError = ref<unknown>('')
const password = ref('')
const displayName = ref<string>('')
const displayAvatar = ref<string>('')
const deviceBar = ref<{ retryPermissions: () => Promise<void> }>()
const mediaState = ref({
  initializing: true,
  videoDenied: false,
  audioDenied: false,
})

if (!localStreamId.value) localStreamId.value = crypto.randomUUID()

const whip = useWhipClient(localStreamId.value)
let joinGeneration = 0
let handedOff = false

const goHome = () => {
  activeMeetingId.value = ''
  recordsRoomId.value = ''
  meetingJoined.value = false
  history.pushState(null, '', '/')
}

const join = async () => {
  if (loading.value) return
  const generation = ++joinGeneration
  loading.value = true
  joinError.value = ''

  try {
    await ensureAuth()
    if (generation !== joinGeneration) return
    const name = displayName.value || getStorageUserId()
    const joined = await joinMeeting(
      props.meetingId,
      name,
      password.value || undefined
    )
    if (generation !== joinGeneration) return

    setLogMeeting(props.meetingId)
    log('info', 'joined_meeting', '', {
      meetingId: props.meetingId,
      name,
      streamId: joined.streamId,
    })
    joinedMeetingNo.value = joined.meetingNo
    joinPassword.value = password.value
    localStreamId.value = joined.streamId
    whip.value.setStreamId(joined.streamId)
    whip.value.setUserName(name)
    whip.value.setUserAvatar(displayAvatar.value)
    setStorageName(displayName.value)

    handedOff = true
    meetingJoined.value = true
    whip.value.setSyncUserStatus(status => {
      if (meetingJoined.value)
        void setPresence(props.meetingId, status, joined.streamId)
    })
    void whip.value.restart()
  } catch (e) {
    if (generation !== joinGeneration || isAuthRedirectError(e)) return
    joinError.value = e
    log('error', 'join_meeting_failed', String(e), {
      meetingId: props.meetingId,
    })
  } finally {
    if (generation === joinGeneration) loading.value = false
  }
}

onMounted(async () => {
  const params = new URLSearchParams(window.location.search)
  displayName.value =
    params.get('name') || getStorageName() || authState.value.profileName || ''
  displayAvatar.value = params.get('avatar') || ''
  try {
    await ensureAuth(`${window.location.pathname}${window.location.search}`)
    if (!displayName.value && authState.value.profileName) {
      displayName.value = authState.value.profileName
    }
  } catch (e) {
    if (!isAuthRedirectError(e)) joinError.value = e
  }
})

onUnmounted(() => {
  if (!handedOff) joinGeneration++
})
</script>

<template>
  <div class="flex flex-col items-center gap-6 px-4 py-8 short-wide:flex-row short-wide:items-center short-wide:justify-center short-wide:gap-6 short-wide:py-4">
    <div class="w-full max-w-90 short-wide:min-w-0 short-wide:flex-1">
      <div class="mb-2 flex items-center justify-between gap-2 text-xs text-muted">
        <button
          type="button"
          class="rounded-lg bg-transparent px-2 py-1 text-muted transition-colors hover:bg-control-hover hover:text-heading"
          data-testid="prepare-back-home"
          @click="goHome"
        >
          ← {{ t('back_home') }}
        </button>
        <code class="font-mono tracking-wider text-accent">{{ props.meetingId }}</code>
      </div>
      <div class="relative w-full">
        <Player class="max-w-full" :stream="whip.stream" :muted="true" width="min(22.5rem, 92vw)" :audio="whip.userStatus.audioStartedAt > 0" :video="whip.userStatus.videoStartedAt > 0" :self="true" :screen="whip.userStatus.screen" :facing-mode="whip.cameraFacingMode" :name="displayName" :avatar="displayAvatar" :show-mic-indicator="false" />
        <div
          v-if="mediaState.initializing && whip.userStatus.videoStartedAt === 0"
          class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-3 rounded-2xl bg-slate-950/90 p-4 text-center text-slate-200"
          data-testid="prepare-media-loading"
        >
          <Loading class="h-7 w-7 text-indigo-400" />
          <p class="text-sm text-muted">{{ t('camera_starting') }}</p>
        </div>
        <div
          v-else-if="whip.userStatus.videoStartedAt === 0 && (mediaState.videoDenied || mediaState.audioDenied)"
          class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-2.5 rounded-2xl bg-slate-950/92 p-5 text-center"
          data-testid="prepare-permission-guide"
        >
          <p class="text-sm font-semibold text-white">{{ t('media_permission_needed') }}</p>
          <p class="text-xs leading-relaxed text-slate-300">{{ t('media_permission_guide') }}</p>
          <button
            type="button"
            class="btn-secondary mt-1 px-3.5 py-1.5 text-xs"
            data-testid="prepare-request-permission"
            @click="deviceBar?.retryPermissions()"
          >
            {{ t('retry_permission') }}
          </button>
        </div>
      </div>
    </div>

    <div class="flex w-full flex-col items-center gap-4 short-wide:min-w-0 short-wide:max-w-lg short-wide:flex-1">
      <label class="flex w-full max-w-90 flex-wrap items-center justify-center gap-2 text-foreground">
        <span class="text-sm font-medium whitespace-nowrap">{{ t('your_name') }}</span>
        <input
          v-model="displayName"
          class="input-control w-56 min-w-0 max-w-full flex-1 text-center"
          data-testid="name-input"
        />
      </label>

      <label v-if="joinError" class="flex w-full max-w-90 flex-wrap items-center justify-center gap-2 text-foreground">
        <span class="text-sm font-medium whitespace-nowrap">{{ t('password') }}</span>
        <input
          v-model="password"
          type="password"
          class="input-control w-56 min-w-0 max-w-full flex-1 text-center"
          data-testid="password-input"
        />
      </label>

      <p v-if="joinError" class="max-w-90 text-center text-sm break-words text-danger" data-testid="join-error">{{ errorText(joinError) }}</p>

      <div class="panel flex max-w-full items-center justify-center gap-1.5 px-3 py-2 sm:gap-2" data-testid="prepare-device-panel">
        <DeviceBar ref="deviceBar" prejoin :stream-id="localStreamId" @media-state="mediaState = $event" />
      </div>

      <MicTest class="max-w-full" :stream="whip.stream" :audio="whip.userStatus.audioStartedAt > 0" />

      <button class="btn-primary min-w-44 text-lg" data-testid="join-room" :disabled="loading" @click="join()">
        <Loading v-if="loading" />
        {{ t('join') }}{{ loading ? '...' : '' }}
      </button>
    </div>
  </div>
</template>
