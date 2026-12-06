<script setup lang="ts">
import type { AiCatalog, AiSelection, AiStage } from '../lib/api'
import { t } from '../lib/i18n'

const props = defineProps<{
  catalog: AiCatalog
  stages: AiStage[]
  disabled?: boolean
  prefix: string
}>()
const model = defineModel<AiSelection>({ required: true })
const labels = {
  realtimeAsr: 'ai_realtime_asr',
  correction: 'ai_correction',
  translation: 'ai_translation',
  transcription: 'ai_transcription',
  minutes: 'ai_minutes',
  cleanup: 'ai_cleanup',
} as const
const update = (stage: AiStage, event: Event) => {
  model.value = {
    ...model.value,
    [stage]: (event.target as HTMLSelectElement).value,
  }
}
</script>

<template>
  <div class="flex flex-col gap-3">
    <label v-for="stage in props.stages" :key="stage" class="flex flex-wrap items-center justify-between gap-2 text-sm">
      <span>{{ t(labels[stage]) }}</span>
      <select class="input-control max-w-full px-2 py-1.5 text-sm" :value="model[stage]" :disabled="disabled" :data-testid="`${prefix}-${stage}`" @change="update(stage, $event)">
        <option value="">{{ t('ai_default') }}<template v-if="catalog[stage]?.find(option => option.id === '')"> · {{ catalog[stage].find(option => option.id === '')?.label }}</template></option>
        <option v-for="option in catalog[stage]?.filter(option => option.id)" :key="option.id" :value="option.id">{{ option.id === 'off' ? t('ai_off') : option.label }}</option>
        <option v-if="model[stage] && !catalog[stage]?.some(option => option.id === model[stage])" :value="model[stage]" disabled>{{ t('ai_unavailable') }}</option>
      </select>
    </label>
  </div>
</template>
