<script setup lang="ts">
import { ref } from 'vue'
import { t } from '../lib/i18n'
import { delStorage } from '../lib/storage'
import { meetingId } from '../store/atoms'
import { setting } from '../store/setting'
import SettingItem from './setting-item.vue'

const isReset = ref(false)
</script>

<template>
  <div class="flex flex-col">
    <SettingItem :label="t('local_storage')" :tooltips="[
      t('storage_homepage_only'),
      t('storage_single_use'),
      t('storage_settings_unchanged')
    ]">
      <button
        class="px-3 py-1.5 rounded-lg bg-rose-600 text-white text-sm font-medium transition-colors hover:bg-rose-500 disabled:bg-slate-600 disabled:pointer-events-none"
        :disabled="isReset || !!meetingId"
        @click="delStorage(); isReset = true"
      >
        {{ t('reset') }}
      </button>
    </SettingItem>
    <SettingItem :label="t('hide_share_screen_button')" :tooltips="[
      t('share_hidden_mobile'),
      t('share_mobile_unavailable')
    ]">
      <button
        class="relative flex h-6 w-11 shrink-0 items-center rounded-full transition-colors duration-300"
        :class="setting.screenShareButtonShowed ? 'bg-indigo-500' : 'bg-control-hover'"
        @click="setting.screenShareButtonShowed = !setting.screenShareButtonShowed"
      >
        <span
          class="h-4 w-5 transform rounded-full bg-white transition-transform duration-300"
          :class="setting.screenShareButtonShowed ? 'translate-x-5' : 'translate-x-1'"
        />
      </button>
    </SettingItem>
  </div>
</template>
