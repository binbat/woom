<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { t } from '../lib/i18n'
import { getStorageUserId } from '../lib/storage'
import { meetingId, meetingJoined, roomInfo } from '../store/atoms'
import SettingAdvanced from './settings-advanced.vue'
import SettingGeneral from './settings-general.vue'
import SettingMedia from './settings-media.vue'
import SettingMeeting from './settings-meeting.vue'
import SvgAdvanced from './svg/advanced.vue'
import SvgClose from './svg/close.vue'
import SvgGeneral from './svg/general.vue'
import SvgMedia from './svg/media.vue'
import SvgMeeting from './svg/meeting.vue'

defineProps<{ streamId?: string }>()

const emit = defineEmits<{
  close: []
}>()

type TabId = 'general' | 'media' | 'advanced' | 'meeting'

const activeTab = ref<TabId>('general')
const modal = ref<HTMLDialogElement>()
const isInCallOwner = computed(
  () =>
    meetingJoined.value &&
    !!meetingId.value &&
    roomInfo.value.owner === getStorageUserId()
)
const visibleOptions = computed(() => [
  { id: 'general' as const, label: 'general' as const, icon: SvgGeneral },
  { id: 'media' as const, label: 'media' as const, icon: SvgMedia },
  { id: 'advanced' as const, label: 'advanced' as const, icon: SvgAdvanced },
  ...(isInCallOwner.value
    ? [
        {
          id: 'meeting' as const,
          label: 'meeting_settings_tab' as const,
          icon: SvgMeeting,
        },
      ]
    : []),
])
const activeTitleKey = computed(() =>
  activeTab.value === 'meeting' ? 'meeting_settings_tab' : activeTab.value
)

watch(isInCallOwner, allowed => {
  if (!allowed && activeTab.value === 'meeting') activeTab.value = 'general'
})

onMounted(() => {
  modal.value?.showModal()
})
</script>

<template>
  <Teleport to="body">
    <dialog
      ref="modal"
      class="fixed inset-0 m-0 h-dvh w-full max-w-none max-h-none overflow-hidden border-0 p-0 bg-black/70 backdrop-blur-sm"
      aria-labelledby="settings-title"
      data-testid="settings-overlay"
      @close="emit('close')"
    >
      <div class="flex h-full w-full lg:items-center lg:justify-center">
        <div class="flex flex-col w-full h-full pb-[env(safe-area-inset-bottom)] lg:w-[42rem] lg:h-[30rem] bg-surface lg:border lg:border-line lg:rounded-2xl lg:shadow-2xl text-foreground overflow-hidden" data-testid="settings-dialog">
          <div class="flex shrink-0 items-center justify-between border-b border-line px-4 py-2.5 lg:py-3" :style="{ paddingTop: 'max(0.625rem, env(safe-area-inset-top, 0px))' }">
            <span class="w-11 lg:w-8" aria-hidden="true" />
            <h1 id="settings-title" class="text-base font-semibold tracking-wide sm:text-lg">{{ t('settings') }}</h1>
            <button class="inline-grid h-11 w-11 place-items-center rounded-lg bg-transparent text-muted transition-colors hover:bg-control-hover hover:text-heading lg:h-8 lg:w-8" :aria-label="t('close_settings')" data-testid="settings-close" @click="emit('close')">
              <SvgClose />
            </button>
          </div>
          <div class="flex min-h-0 flex-1 flex-col md:flex-row">
            <nav class="flex shrink-0 gap-1.5 overflow-x-auto border-b border-line px-3 py-2 md:w-44 md:flex-col md:gap-1 md:overflow-y-auto md:border-r md:border-b-0 md:p-2">
              <button
                v-for="{ id, label, icon: Icon } in visibleOptions"
                :key="id"
                type="button"
                :data-testid="`settings-tab-${id}`"
                class="flex shrink-0 items-center gap-2 rounded-xl px-3 py-2 text-xs font-medium whitespace-nowrap transition-colors md:w-full md:text-sm"
                :class="activeTab === id ? 'bg-indigo-600 text-white' : 'bg-transparent text-muted hover:bg-control-hover hover:text-heading'"
                @click="activeTab = id"
              >
                <component :is="Icon" class="size-4 shrink-0" />
                <span>{{ t(label) }}</span>
              </button>
            </nav>
            <main class="min-w-0 flex-1 overflow-y-auto p-4" data-testid="settings-content">
              <h2 class="mb-4 text-base font-semibold text-heading">{{ t(activeTitleKey) }}</h2>
              <SettingGeneral v-if="activeTab === 'general'" />
              <SettingMedia v-if="activeTab === 'media'" :stream-id="streamId" />
              <SettingAdvanced v-if="activeTab === 'advanced'" />
              <SettingMeeting v-if="activeTab === 'meeting' && isInCallOwner" @close="emit('close')" />
            </main>
          </div>
        </div>
      </div>
    </dialog>
  </Teleport>
</template>
