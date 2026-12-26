<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue'
import Layout from '../components/layout.vue'
import Prepare from '../components/prepare.vue'
import WakeLock from '../components/use/wakeLock'
import { authState, ensureAuth, isAuthRedirectError } from '../lib/auth'
import { meetingJoined } from '../store/atoms'

defineProps<{ meetingId: string }>()

const lock = new WakeLock()
const authReady = ref(authState.value.authenticated)

watch(
  meetingJoined,
  joined => {
    if (joined) {
      lock.request()
    } else {
      lock.release()
    }
  },
  { immediate: true }
)

onMounted(async () => {
  if (authReady.value) return
  try {
    await ensureAuth(`${window.location.pathname}${window.location.search}`)
    authReady.value = true
  } catch (error) {
    if (!isAuthRedirectError(error)) {
      authReady.value = true
    }
  }
})

onUnmounted(() => {
  lock.release()
})
</script>

<template>
  <div class="flex flex-col justify-around min-h-screen">
    <Layout v-if="meetingJoined" :meeting-id="meetingId" />
    <Prepare v-else-if="authReady" :meeting-id="meetingId" />
  </div>
</template>
