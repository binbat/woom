<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue'
import { joinMeeting, setPresence } from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { log, setLogMeeting } from '../lib/log'
import {
  getStorageName,
  getStorageUserId,
  setStorageName,
} from '../lib/storage'
import {
  joinedMeetingNo,
  joinPassword,
  localStreamId,
  meetingJoined,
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

const localUserId = getStorageUserId()
if (!localStreamId.value) localStreamId.value = crypto.randomUUID()

const whip = useWhipClient(localStreamId.value)
let joinGeneration = 0
let handedOff = false

const join = async () => {
  if (loading.value) return
  const generation = ++joinGeneration
  loading.value = true
  joinError.value = ''

  const name = displayName.value || localUserId
  try {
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
    setStorageName(displayName.value)

    handedOff = true
    meetingJoined.value = true
    whip.value.setSyncUserStatus(status => {
      if (meetingJoined.value)
        void setPresence(props.meetingId, status, joined.streamId)
    })
    void whip.value.restart()
  } catch (e) {
    if (generation !== joinGeneration) return
    joinError.value = e
    log('error', 'join_meeting_failed', String(e), {
      meetingId: props.meetingId,
    })
  } finally {
    if (generation === joinGeneration) loading.value = false
  }
}

onMounted(() => {
  const urlName = new URLSearchParams(window.location.search).get('name')
  displayName.value = urlName || getStorageName() || ''
})

onUnmounted(() => {
  if (!handedOff) joinGeneration++
})
</script>

<template>
  <div class="flex flex-col items-center gap-6 py-8 px-4">
    <Player :stream="whip.stream" :muted="true" width="min(360px, 92vw)" :audio="whip.userStatus.audio" :video="whip.userStatus.video" :self="true" :screen="whip.userStatus.screen" :facing-mode="whip.cameraFacingMode" :name="displayName" :show-mic-indicator="false" />

    <label class="flex items-center gap-3 text-foreground">
      <span class="text-sm font-medium whitespace-nowrap">{{ t('your_name') }}</span>
      <input
        v-model="displayName"
        class="input-control w-56 text-center"
        data-testid="name-input"
      />
    </label>

    <label v-if="joinError" class="flex items-center gap-3 text-foreground">
      <span class="text-sm font-medium whitespace-nowrap">{{ t('password') }}</span>
      <input
        v-model="password"
        type="password"
        class="input-control w-56 text-center"
        data-testid="password-input"
      />
    </label>

    <p v-if="joinError" class="text-sm text-danger" data-testid="join-error">{{ errorText(joinError) }}</p>

    <div class="panel flex items-center justify-center px-3 py-2">
      <DeviceBar :stream-id="localStreamId" />
    </div>

    <MicTest :stream="whip.stream" :audio="whip.userStatus.audio" />

    <button class="btn-primary min-w-44 text-lg" data-testid="join-room" :disabled="loading" @click="join()">
      <Loading v-if="loading" />
      {{ t('join') }}{{ loading ? '...' : '' }}
    </button>
  </div>
</template>
