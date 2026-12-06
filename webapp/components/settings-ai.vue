<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import {
  type AiCatalog,
  defaultAiSelection,
  getAiModels,
  getRoom,
  setMeetingAi,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { getStorage } from '../lib/storage'
import {
  joinedMeetingNo,
  meetingAi,
  meetingAiVersion,
  meetingId,
  roomInfo,
} from '../store/atoms'
import AiModels from './ai-models.vue'

const catalog = ref<AiCatalog>()
const draft = ref(defaultAiSelection())
const version = ref(0)
const baseline = ref(JSON.stringify(defaultAiSelection()))
const busy = ref(false)
const error = ref<unknown>('')
const saved = ref(false)
const owner = computed(() => roomInfo.value.owner === getStorage().stream)
const dirty = computed(() => JSON.stringify(draft.value) !== baseline.value)
const load = async () => {
  error.value = ''
  busy.value = true
  try {
    const [models, room] = await Promise.all([
      getAiModels(),
      getRoom(meetingId.value),
    ])
    catalog.value = models
    if (room.meeting?.meetingNo !== joinedMeetingNo.value) return
    meetingAi.value = room.meeting.ai
    meetingAiVersion.value = room.meeting.aiVersion
    baseline.value = JSON.stringify(room.meeting.ai)
    draft.value = { ...room.meeting.ai }
    version.value = room.meeting.aiVersion
  } catch (e) {
    error.value = e
  } finally {
    busy.value = false
  }
}
watch(meetingAiVersion, () => {
  if (!dirty.value) {
    baseline.value = JSON.stringify(meetingAi.value)
    draft.value = { ...meetingAi.value }
    version.value = meetingAiVersion.value
  }
})
const save = async () => {
  busy.value = true
  error.value = ''
  saved.value = false
  try {
    await setMeetingAi(
      meetingId.value,
      joinedMeetingNo.value,
      version.value,
      draft.value
    )
    await load()
    saved.value = true
  } catch (e) {
    error.value = e
  } finally {
    busy.value = false
  }
}
onMounted(load)
</script>

<template>
  <div class="flex flex-col gap-4" data-testid="meeting-ai-settings">
    <p class="text-sm text-muted">{{ t('ai_switch_help') }}</p>
    <p v-if="!owner" class="text-sm text-muted">{{ t('ai_owner_only') }}</p>
    <AiModels v-if="catalog" v-model="draft" :catalog="catalog" :stages="['realtimeAsr', 'correction', 'translation']" :disabled="!owner || busy" prefix="meeting-ai" />
    <p class="text-xs text-muted">{{ t('ai_translation_help') }}</p>
    <div class="flex gap-2">
      <button v-if="owner" class="btn-primary" :disabled="busy || !catalog || !dirty" data-testid="meeting-ai-save" @click="save">{{ t('save') }}</button>
      <button class="btn-secondary" :disabled="busy" data-testid="meeting-ai-reload" @click="load">{{ t('refresh') }}</button>
    </div>
    <p v-if="saved" class="text-sm text-success" data-testid="meeting-ai-saved">{{ t('ai_saved') }}</p>
    <p v-if="error" class="text-sm text-danger" data-testid="meeting-ai-error">{{ errorText(error) }}</p>
  </div>
</template>
