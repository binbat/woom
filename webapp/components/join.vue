<script setup lang="ts">
import { onMounted, ref } from 'vue'
import {
  type AiCatalog,
  defaultAiSelection,
  getAiModels,
  newRoom,
  newUser,
  setApiToken,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import {
  delStorage,
  getStorage,
  setStorage,
  setStorageMeeting,
  setStorageStream,
} from '../lib/storage'
import { hasWebRtc } from '../lib/util'
import { adminMode, meetingId } from '../store/atoms'
import AiModels from './ai-models.vue'
import Records from './records.vue'
import Settings from './settings.vue'
import SvgChevron from './svg/chevron.vue'
import SvgSetting from './svg/setting.vue'

const webrtcAvailable = hasWebRtc()
const tmpId = ref<string>('')
// room id from the URL path only: the records section must never appear on
// the bare welcome page, not even for an id typed into the input
const pathId = ref<string>('')
const isSetting = ref(false)
const showAi = ref(false)
const ai = ref(defaultAiSelection())
const catalog = ref<AiCatalog>()
const createError = ref<unknown>('')
const creating = ref(false)
const toggleAi = async () => {
  showAi.value = !showAi.value
  if (!showAi.value || catalog.value) return
  try {
    await getLoginStatus()
    catalog.value = await getAiModels()
  } catch (e) {
    createError.value = e
  }
}

let loginTask: Promise<void> | undefined
const getLoginStatus = () => {
  loginTask ??= login().finally(() => {
    loginTask = undefined
  })
  return loginTask
}
const login = async () => {
  const user = getStorage()
  if (!user.token || !user.stream) {
    const res = await newUser()
    user.token = res.token
    user.stream = res.streamId
    setStorage(user)
  }

  setApiToken(user.token)
  if (user.stream) setStorageStream(user.stream)
}

const enterMeeting = (id: string) => {
  setStorageMeeting(id)
  meetingId.value = id
  history.pushState(null, '', `/${id}${window.location.search}`)
}

const newMeeting = async () => {
  creating.value = true
  createError.value = ''
  try {
    await getLoginStatus()
    const id = (await newRoom(ai.value)).roomId
    enterMeeting(id)
  } catch (e) {
    createError.value = e
  } finally {
    creating.value = false
  }
}

const joinMeeting = async () => {
  await getLoginStatus()
  enterMeeting(tmpId.value)
}

onMounted(() => {
  // /admin is the console path, never a room id
  if (adminMode.value) return
  const id = window.location.pathname.replace('/', '')
  if (id) {
    tmpId.value = id
    pathId.value = id
  }
})
</script>

<template>
  <div class="panel w-full max-w-2xl p-6 sm:p-8 flex flex-col gap-5">
    <p v-if="!webrtcAvailable" role="alert" class="text-center text-sm text-danger" data-testid="unsupported-browser">{{ t('unsupported_browser') }}</p>
    <div class="flex flex-wrap items-stretch justify-center gap-1.5 sm:gap-3">
      <div class="flex w-full shrink-0 rounded-xl sm:w-auto" :class="{ 'shadow-lg shadow-indigo-950/40': !tmpId }">
        <button class="btn-primary flex-1 px-3 shadow-none sm:flex-none sm:px-5" :class="{ 'rounded-r-none': !tmpId }" data-testid="new-meeting" :disabled="!webrtcAvailable || !!tmpId || creating" @click="newMeeting()">{{ t('new_meeting') }}</button>
        <button
          v-if="!tmpId"
          class="inline-flex items-center justify-center gap-1 rounded-r-xl border-l border-indigo-400/40 bg-indigo-600 px-3 text-white transition-colors hover:bg-indigo-500 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-indigo-300 disabled:pointer-events-none disabled:bg-slate-600"
          :aria-label="t('ai_create_options')"
          :title="t('ai_create_options')"
          :aria-expanded="showAi"
          aria-controls="create-ai-options"
          :disabled="!webrtcAvailable || creating"
          data-testid="create-ai-toggle"
          @click="toggleAi"
        >
          <span class="text-xs font-semibold tracking-wide">AI</span>
          <SvgChevron class="size-3.5 transition-transform" :class="{ 'rotate-180': showAi }" />
        </button>
      </div>
      <input
        v-model="tmpId"
        class="input-control w-0 min-w-0 flex-1 text-center font-mono text-sm tracking-normal sm:w-auto sm:text-xl sm:tracking-widest"
        :placeholder="t('enter_meeting_id')"
        data-testid="meeting-id-input"
        maxlength="11"
      />
      <button class="btn-primary shrink-0 px-2.5 sm:px-5" data-testid="join-meeting" :disabled="!webrtcAvailable || !tmpId" @click="joinMeeting()">{{ t('join') }}</button>
      <button class="btn-secondary shrink-0 px-3" :aria-label="t('settings')" data-testid="settings-toggle" @click="isSetting = true"><SvgSetting /></button>
    </div>
    <div v-if="showAi && !tmpId" id="create-ai-options" class="rounded-xl border border-line bg-control p-4 sm:p-5" data-testid="create-ai-options">
      <h3 class="mb-4 text-sm font-semibold text-heading">{{ t('ai_create_options') }}</h3>
      <AiModels v-if="catalog" v-model="ai" :catalog="catalog" :stages="['realtimeAsr', 'correction', 'translation']" prefix="create-ai" />
      <p class="mt-4 border-t border-line pt-3 text-xs leading-relaxed text-muted">{{ t('ai_translation_help') }}</p>
    </div>
    <p v-if="createError" class="text-sm text-danger" data-testid="create-meeting-error">{{ errorText(createError) }}</p>
    <p class="text-center text-sm text-muted">
      {{ t('reset_help') }}
      <a class="ml-1 text-danger underline underline-offset-2 cursor-pointer" @click="delStorage">{{ t('reset') }}</a>
    </p>
    <Settings v-if="isSetting" @close="isSetting = false" />
  </div>
  <Records v-if="pathId" :room-id="pathId" />
</template>
