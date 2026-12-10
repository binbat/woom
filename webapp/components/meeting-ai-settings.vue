<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import {
  type AiCatalog,
  type AiSelection,
  defaultAiSelection,
  getAiModels,
  getRoom,
  setMeetingAi,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import { getStorageStream } from '../lib/storage'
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
const owner = computed(() => roomInfo.value.owner === getStorageStream())
const dirty = computed(() => JSON.stringify(draft.value) !== baseline.value)
// meetingAi/meetingAiVersion are maintained by the room snapshot stream
// (layout.vue); this panel only reads them. The authoritative refresh path
// is GET /room so the panel also works while the event stream is reconnecting.
const apply = (ai: AiSelection, aiVersion: number) => {
  baseline.value = JSON.stringify(ai)
  draft.value = { ...ai }
  version.value = aiVersion
}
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
    apply(room.meeting.ai, room.meeting.aiVersion)
  } catch (e) {
    error.value = e
  } finally {
    busy.value = false
  }
}
// live updates from the event stream replace the editor only while the
// owner has no pending edits; a dirty draft keeps its version so a stale
// save fails with a conflict instead of silently overwriting
watch(meetingAiVersion, () => {
  if (!dirty.value) apply(meetingAi.value, meetingAiVersion.value)
})
watch(dirty, value => {
  if (value) saved.value = false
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
