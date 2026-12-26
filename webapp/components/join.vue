<script setup lang="ts">
import { onMounted, ref } from 'vue'
import {
  type AiCatalog,
  defaultAiSelection,
  getAiModels,
  newRoom,
} from '../lib/api'
import {
  authState,
  ensureAuth,
  isAuthRedirectError,
  probeAuthStatus,
  signIn,
  signOut,
} from '../lib/auth'
import { errorText, t } from '../lib/i18n'
import { delStorage, setStorageMeeting } from '../lib/storage'
import { hasWebRtc } from '../lib/util'
import {
  adminMode,
  meetingId,
  pendingCreateRecording,
  recordsRoomId,
} from '../store/atoms'
import AiModels from './ai-models.vue'
import Settings from './settings.vue'
import SvgChevron from './svg/chevron.vue'
import SvgSetting from './svg/setting.vue'

const webrtcAvailable = hasWebRtc()
const tmpId = ref<string>('')
const isSetting = ref(false)
const showAi = ref(false)
const ai = ref(defaultAiSelection())
const createRecording = ref({
  minutes: false,
  audio: false,
  video: false,
})
const catalog = ref<AiCatalog>()
const createError = ref<unknown>('')
const creating = ref(false)
const recordingOptions = [
  { key: 'minutes', label: 'record_minutes', testId: 'create-record-minutes' },
  { key: 'audio', label: 'record_audio', testId: 'create-record-audio' },
  { key: 'video', label: 'record', testId: 'create-record-video' },
] as const

const toggleAi = async () => {
  showAi.value = !showAi.value
  if (!showAi.value || catalog.value) return
  try {
    await ensureAuth()
    catalog.value = await getAiModels()
  } catch (e) {
    if (!isAuthRedirectError(e)) createError.value = e
  }
}

const enterMeeting = (id: string) => {
  recordsRoomId.value = ''
  setStorageMeeting(id)
  meetingId.value = id
  history.pushState(null, '', `/${id}${window.location.search}`)
}

const newMeeting = async () => {
  creating.value = true
  createError.value = ''
  try {
    await ensureAuth()
    const id = (await newRoom(ai.value)).roomId
    pendingCreateRecording.value =
      createRecording.value.minutes ||
      createRecording.value.audio ||
      createRecording.value.video
        ? { roomId: id, ...createRecording.value }
        : null
    enterMeeting(id)
  } catch (e) {
    if (!isAuthRedirectError(e)) createError.value = e
  } finally {
    creating.value = false
  }
}

const joinMeeting = async () => {
  const id = tmpId.value.trim()
  if (!id) return
  try {
    await ensureAuth(`/${encodeURIComponent(id)}${window.location.search}`)
    enterMeeting(id)
  } catch (e) {
    if (!isAuthRedirectError(e)) createError.value = e
  }
}

onMounted(() => {
  void probeAuthStatus()
  // /admin is the console path, never a room id
  if (adminMode.value || webrtcAvailable) return
  const id = window.location.pathname.replace(/^\/+|\/+$/g, '')
  if (id && !id.includes('/')) {
    tmpId.value = decodeURIComponent(id)
  }
})
</script>

<template>
  <div class="panel w-full max-w-2xl p-6 sm:p-8 flex flex-col gap-5">
    <p v-if="!webrtcAvailable" role="alert" class="text-center text-sm text-danger" data-testid="unsupported-browser">{{ t('unsupported_browser') }}</p>
    <div class="flex flex-wrap items-stretch justify-center gap-1.5 sm:gap-3">
      <div class="flex w-full shrink-0 rounded-xl shadow-lg shadow-indigo-950/40 sm:w-auto">
        <button class="btn-primary flex-1 rounded-r-none px-3 shadow-none sm:flex-none sm:px-5" data-testid="new-meeting" :disabled="!webrtcAvailable || creating" @click="newMeeting()">{{ t('new_meeting') }}</button>
        <button
          class="inline-flex items-center justify-center rounded-r-xl border-l border-indigo-400/40 bg-indigo-600 px-2.5 text-white transition-colors hover:bg-indigo-500 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-indigo-300 disabled:pointer-events-none disabled:bg-slate-600"
          :aria-label="t('create_meeting_options')"
          :data-tooltip="t('create_meeting_options')"
          :aria-expanded="showAi"
          aria-controls="create-ai-options"
          :disabled="!webrtcAvailable || creating"
          data-testid="create-ai-toggle"
          @click="toggleAi"
        >
          <SvgChevron class="size-4 transition-transform" :class="{ 'rotate-180': showAi }" />
        </button>
      </div>
      <input
        v-model="tmpId"
        class="input-control w-0 min-w-0 flex-1 text-center font-mono text-sm tracking-normal placeholder:font-sans placeholder:text-sm sm:w-auto sm:text-xl sm:tracking-widest sm:placeholder:text-base placeholder:tracking-normal"
        :placeholder="t('enter_meeting_id')"
        data-testid="meeting-id-input"
        maxlength="11"
        @keyup.enter="tmpId && webrtcAvailable && joinMeeting()"
      />
      <button class="btn-primary shrink-0 px-2.5 sm:px-5" data-testid="join-meeting" :disabled="!webrtcAvailable || !tmpId" @click="joinMeeting()">{{ t('join') }}</button>
      <button class="btn-secondary shrink-0 px-3" :aria-label="t('settings')" :data-tooltip="t('settings')" data-testid="settings-toggle" @click="isSetting = true"><SvgSetting /></button>
    </div>
    <div v-if="showAi" id="create-ai-options" class="flex flex-col gap-4 rounded-xl border border-line bg-control p-4 sm:p-5" data-testid="create-ai-options">
      <h3 class="text-sm font-semibold text-heading">{{ t('create_meeting_options') }}</h3>
      <div class="flex flex-col gap-2">
        <p class="text-xs font-medium text-muted">{{ t('recording_auto_start') }}</p>
        <div class="flex flex-col gap-1">
          <button
            v-for="option in recordingOptions"
            :key="option.key"
            type="button"
            role="switch"
            :aria-checked="createRecording[option.key]"
            class="flex items-center justify-between gap-3 rounded-xl bg-transparent px-3 py-2 text-left text-sm text-foreground transition-colors hover:bg-control-hover"
            :data-testid="option.testId"
            @click="createRecording[option.key] = !createRecording[option.key]"
          >
            <span>{{ t(option.label) }}</span>
            <span
              class="relative flex h-6 w-11 shrink-0 items-center rounded-full transition-colors duration-300"
              :class="createRecording[option.key] ? 'bg-indigo-500' : 'bg-control-hover'"
            >
              <span
                class="h-4 w-5 transform rounded-full bg-white transition-transform duration-300"
                :class="createRecording[option.key] ? 'translate-x-5' : 'translate-x-1'"
              />
            </span>
          </button>
        </div>
      </div>
      <div class="flex flex-col gap-3 border-t border-line pt-4">
        <p class="text-xs font-medium text-muted">{{ t('ai_create_options') }}</p>
        <AiModels v-if="catalog" v-model="ai" :catalog="catalog" :stages="['realtimeAsr', 'correction', 'translation']" prefix="create-ai" />
        <p class="text-xs leading-relaxed text-muted">{{ t('ai_translation_help') }}</p>
      </div>
    </div>
    <p v-if="createError" class="text-sm text-danger" data-testid="create-meeting-error">{{ errorText(createError) }}</p>
    <div
      v-if="authState.oidcRequired"
      class="flex flex-wrap items-center justify-center gap-3 border-t border-line pt-4 text-sm"
      data-testid="oidc-auth-bar"
    >
      <template v-if="authState.authenticated">
        <span class="text-muted" data-testid="oidc-user">
          {{ t('signed_in_as', { name: authState.profileName || authState.userId }) }}
        </span>
        <button
          type="button"
          class="btn-secondary px-3 py-1.5 text-xs"
          data-testid="oidc-sign-out"
          @click="signOut()"
        >
          {{ t('sign_out') }}
        </button>
      </template>
      <button
        v-else
        type="button"
        class="btn-secondary px-4 py-1.5 text-sm"
        data-testid="oidc-sign-in"
        @click="signIn()"
      >
        {{ t('sign_in') }}
      </button>
    </div>
    <p class="text-center text-sm text-muted">
      {{ t('reset_help') }}
      <a class="ml-1 text-danger underline underline-offset-2 cursor-pointer" @click="delStorage">{{ t('reset') }}</a>
    </p>
    <Settings v-if="isSetting" @close="isSetting = false" />
  </div>
</template>
