<script setup lang="ts">
import type { AiCatalog, AiSelection, AiStage } from '../lib/api'
import { type MessageKey, t } from '../lib/i18n'

const props = defineProps<{
  catalog: AiCatalog
  stages: AiStage[]
  disabled?: boolean
  prefix: string
}>()
const model = defineModel<AiSelection>({ required: true })
const labels: Record<AiStage, MessageKey> = {
  realtimeAsr: 'ai_realtime_asr',
  correction: 'ai_correction',
  translation: 'ai_translation',
  transcription: 'ai_transcription',
  minutes: 'ai_minutes',
  cleanup: 'ai_cleanup',
}
const update = (stage: AiStage, event: Event) => {
  model.value = {
    ...model.value,
    [stage]: (event.target as HTMLSelectElement).value,
  }
}
const optionsOf = (stage: AiStage) =>
  props.catalog[stage]?.filter(option => option.id) ?? []
const defaultLabel = (stage: AiStage) =>
  props.catalog[stage]?.find(option => option.id === '')?.label
/** the current choice no longer exists in the catalog (e.g. config removed) */
const missing = (stage: AiStage) =>
  !!model.value[stage] &&
  !props.catalog[stage]?.some(option => option.id === model.value[stage])
</script>

<template>
  <div class="flex flex-col gap-3">
    <label v-for="stage in props.stages" :key="stage" class="flex flex-col gap-2 text-sm sm:flex-row sm:flex-wrap sm:items-center sm:justify-between">
      <span>{{ t(labels[stage]) }}</span>
      <select class="input-control w-full max-w-full px-2 py-1.5 text-sm sm:w-auto" :value="model[stage]" :disabled="disabled" :data-testid="`${prefix}-${stage}`" @change="update(stage, $event)">
        <option value="">{{ t('ai_default') }}<template v-if="defaultLabel(stage)"> · {{ defaultLabel(stage) }}</template></option>
        <option v-for="option in optionsOf(stage)" :key="option.id" :value="option.id">{{ option.id === 'off' ? t('ai_off') : option.label }}</option>
        <option v-if="missing(stage)" :value="model[stage]" disabled>{{ t('ai_unavailable') }}</option>
      </select>
    </label>
  </div>
</template>
