<script setup lang="ts">
import { onMounted, onUnmounted } from 'vue'
import ControlTooltip from './components/control-tooltip.vue'
import { setStorageMeeting } from './lib/storage'
import { hasWebRtc } from './lib/util'
import Admin from './pages/admin.vue'
import Meeting from './pages/meeting.vue'
import RecordsPage from './pages/records.vue'
import Welcome from './pages/welcome.vue'
import {
  adminMode,
  meetingId,
  meetingJoined,
  recordsRoomId,
} from './store/atoms'

const syncRoute = () => {
  const path = window.location.pathname.replace(/\/+$/, '') || '/'
  if (path === '/admin') {
    adminMode.value = true
    recordsRoomId.value = ''
    meetingJoined.value = false
    meetingId.value = ''
    return
  }
  const recordsMatch = /^\/([^/]+)\/records$/.exec(path)
  if (recordsMatch && recordsMatch[1] !== '__webrtc') {
    adminMode.value = false
    meetingJoined.value = false
    meetingId.value = ''
    recordsRoomId.value = decodeURIComponent(recordsMatch[1])
    return
  }
  const roomMatch = /^\/([^/]+)$/.exec(path)
  if (roomMatch && roomMatch[1] !== '__webrtc' && roomMatch[1] !== 'auth') {
    adminMode.value = false
    recordsRoomId.value = ''
    if (hasWebRtc()) {
      const id = decodeURIComponent(roomMatch[1])
      setStorageMeeting(id)
      meetingId.value = id
    } else {
      meetingJoined.value = false
      meetingId.value = ''
    }
    return
  }
  adminMode.value = false
  recordsRoomId.value = ''
  meetingJoined.value = false
  meetingId.value = ''
}

syncRoute()

onMounted(() => {
  window.addEventListener('popstate', syncRoute)
})

onUnmounted(() => {
  window.removeEventListener('popstate', syncRoute)
})
</script>

<template>
  <div class="min-h-screen">
    <Admin v-if="adminMode" />
    <RecordsPage v-else-if="recordsRoomId" :room-id="recordsRoomId" />
    <Meeting v-else-if="meetingId" :meeting-id="meetingId" />
    <Welcome v-else />
    <ControlTooltip />
  </div>
</template>
