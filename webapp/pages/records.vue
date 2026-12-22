<script setup lang="ts">
import Records from '../components/records.vue'
import { t } from '../lib/i18n'
import { setStorageMeeting } from '../lib/storage'
import { meetingId, meetingJoined, recordsRoomId } from '../store/atoms'

const props = defineProps<{ roomId: string }>()

const goHome = () => {
  recordsRoomId.value = ''
  meetingJoined.value = false
  meetingId.value = ''
  history.pushState(null, '', '/')
}

const enterRoom = () => {
  recordsRoomId.value = ''
  setStorageMeeting(props.roomId)
  meetingId.value = props.roomId
  history.pushState(null, '', `/${props.roomId}`)
}
</script>

<template>
  <div class="min-h-screen flex flex-col items-center gap-6 px-4 py-8">
    <div class="flex w-full max-w-2xl flex-wrap items-center justify-between gap-3">
      <button
        type="button"
        class="btn-secondary px-3 py-1.5 text-sm"
        data-testid="records-back-home"
        @click="goHome"
      >
        ← {{ t('back_home') }}
      </button>
      <div class="flex items-center gap-3">
        <code class="font-mono text-sm tracking-wider text-accent">{{ props.roomId }}</code>
        <button
          type="button"
          class="btn-primary px-4 py-1.5 text-sm"
          data-testid="records-enter-room"
          @click="enterRoom"
        >
          {{ t('join') }}
        </button>
      </div>
    </div>
    <Records :room-id="props.roomId" />
  </div>
</template>
