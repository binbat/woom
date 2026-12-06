<script setup lang="ts">
import { ref } from 'vue'
import {
  type AiCatalog,
  type AiSelection,
  defaultAiSelection,
  getAiModels,
} from '../lib/api'
import { errorText, t } from '../lib/i18n'
import AiModels from './ai-models.vue'

const props = defineProps<{ admin?: boolean; transcription?: boolean }>()
const model = defineModel<AiSelection>({ default: defaultAiSelection })
const catalog = ref<AiCatalog>()
const error = ref<unknown>('')
const load = async (event: Event) => {
  if (!(event.target as HTMLDetailsElement).open || catalog.value) return
  try {
    catalog.value = await getAiModels(props.admin)
  } catch (e) {
    error.value = e
  }
}
</script>

<template>
  <details class="rounded-xl border border-line p-3" data-testid="record-ai-options" @toggle="load">
    <summary class="cursor-pointer text-sm text-muted" data-testid="record-ai-toggle">{{ t('ai_record_options') }}</summary>
    <AiModels v-if="catalog" v-model="model" class="mt-3" :catalog="catalog" :stages="transcription ? ['transcription', 'minutes', 'cleanup'] : ['minutes', 'cleanup']" prefix="record-ai" />
    <p v-if="error" class="mt-2 text-sm text-danger" data-testid="record-ai-error">{{ errorText(error) }}</p>
  </details>
</template>
