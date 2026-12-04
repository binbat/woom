<script setup lang="ts">
import { type MessageKey, t } from '../lib/i18n'
import { setting, type Theme } from '../store/setting'
import LanguageSelect from './language-select.vue'
import LayoutSelect from './layout-select.vue'
import SettingItem from './setting-item.vue'

const themeOptions: { label: MessageKey; value: Theme }[] = [
  { label: 'light', value: 'light' },
  { label: 'dark', value: 'dark' },
]
</script>

<template>
  <div class="flex flex-col">
    <SettingItem :label="t('meeting_layout')">
      <LayoutSelect />
    </SettingItem>
    <SettingItem :label="t('theme')">
      <select
        v-model="setting.theme"
        class="input-control px-3 py-1.5 text-sm"
        data-testid="theme-select"
      >
        <option v-for="option in themeOptions" :key="option.value" :value="option.value">
          {{ t(option.label) }}
        </option>
      </select>
    </SettingItem>
    <SettingItem :label="t('language')">
      <LanguageSelect />
    </SettingItem>
    <SettingItem :label="t('caption_auto_translate')">
      <input
        v-model="setting.captionTranslationEnabled"
        type="checkbox"
        class="size-4 accent-sky-500"
        :aria-label="t('caption_auto_translate')"
        data-testid="caption-auto-translate-toggle"
      >
    </SettingItem>
    <SettingItem :label="t('caption_language')">
      <select
        v-model="setting.captionLanguage"
        class="input-control px-3 py-1.5 text-sm"
        :disabled="!setting.captionTranslationEnabled"
        :aria-label="t('caption_language')"
        data-testid="caption-language-select"
      >
        <option value="en">English</option>
        <option value="zh-CN">简体中文</option>
      </select>
    </SettingItem>
  </div>
</template>
