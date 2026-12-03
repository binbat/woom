<script setup lang="ts">
import { languageOptions, t } from '../lib/i18n'
import { setting } from '../store/setting'
</script>

<template>
  <select
    v-model="setting.language"
    class="input-control px-3 py-1.5 text-sm"
    :aria-label="t('language')"
    data-testid="language-select"
  >
    <option v-for="option in languageOptions" :key="option.value" :value="option.value">
      {{ option.label }}
    </option>
  </select>
</template>
