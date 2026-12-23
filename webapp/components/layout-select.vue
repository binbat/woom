<script setup lang="ts">
import { t } from '../lib/i18n'
import { setting } from '../store/setting'
</script>

<template>
  <select v-model="setting.layout" class="input-control min-w-28 px-2 py-1.5 text-sm" :aria-label="t('meeting_layout')" :data-tooltip="t('meeting_layout')" data-testid="layout-select">
    <option value="auto">{{ t('layout_auto') }}</option>
    <option value="grid">{{ t('layout_grid') }}</option>
    <option value="speaker">{{ t('layout_speaker') }}</option>
  </select>
</template>
