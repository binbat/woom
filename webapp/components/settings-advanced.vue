<script setup lang="ts">
import { computed, ref } from 'vue'
import { endMeeting, patchRoom } from '../lib/api'
import { t } from '../lib/i18n'
import { delStorage, getStorageStream } from '../lib/storage'
import { meetingId, roomInfo, roomParticipants } from '../store/atoms'
import { setting } from '../store/setting'
import SettingItem from './setting-item.vue'

const isReset = ref(false)

const isOwner = computed(
  () => !!meetingId.value && roomInfo.value.owner === getStorageStream()
)

const activeParticipants = computed(() =>
  roomParticipants.value.filter(p => !p.leaveAt)
)

const onToggleLocked = async () => {
  await patchRoom(meetingId.value, { locked: !roomInfo.value.locked })
}

const onChangePresenter = async (userId: string) => {
  await patchRoom(meetingId.value, { presenter: userId })
}

const onEndMeeting = async () => {
  await endMeeting(meetingId.value)
}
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
        class="relative flex h-6 w-11 items-center rounded-full transition-colors duration-300"
        :class="setting.screenShareButtonShowed ? 'bg-indigo-500' : 'bg-control-hover'"
        @click="setting.screenShareButtonShowed = !setting.screenShareButtonShowed"
      >
        <span
          class="h-4 w-5 transform rounded-full bg-white transition-transform duration-300"
          :class="setting.screenShareButtonShowed ? 'translate-x-5' : 'translate-x-1'"
        />
      </button>
    </SettingItem>

    <template v-if="isOwner">
      <div class="mt-4 mb-1 px-3 text-xs font-semibold uppercase tracking-wider text-subtle">
        {{ t('room_owner') }}
      </div>
      <SettingItem :label="t('lock_meeting')" :tooltips="[
        t('locked_help')
      ]">
        <button
          class="relative flex h-6 w-11 items-center rounded-full transition-colors duration-300"
          :class="roomInfo.locked ? 'bg-indigo-500' : 'bg-control-hover'"
          @click="onToggleLocked"
        >
          <span
            class="h-4 w-5 transform rounded-full bg-white transition-transform duration-300"
            :class="roomInfo.locked ? 'translate-x-5' : 'translate-x-1'"
          />
        </button>
      </SettingItem>
      <SettingItem :label="t('presenter')" :tooltips="[
        t('presenter_help'),
        t('anyone_help')
      ]">
        <select
          class="input-control px-3 py-1.5 text-sm"
          :value="roomInfo.presenter"
          @change="onChangePresenter(($event.target as HTMLSelectElement).value)"
        >
          <option value="">{{ t('anyone') }}</option>
          <option v-for="p in activeParticipants" :key="p.userId" :value="p.userId">{{ p.name }}</option>
        </select>
      </SettingItem>
      <SettingItem :label="t('end_meeting')" :tooltips="[
        t('end_meeting_help')
      ]">
        <button
          class="px-3 py-1.5 rounded-lg bg-rose-600 text-white text-sm font-medium transition-colors hover:bg-rose-500"
          @click="onEndMeeting"
        >
          {{ t('end') }}
        </button>
      </SettingItem>
    </template>
  </div>
</template>
