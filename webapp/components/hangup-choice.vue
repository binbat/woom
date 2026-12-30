<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue'
import { t } from '../lib/i18n'

defineProps<{
  ending?: boolean
  endError?: boolean
}>()

const emit = defineEmits<{
  leave: []
  end: []
  close: []
}>()

const dialog = ref<HTMLDialogElement>()

onMounted(() => {
  dialog.value?.showModal()
})

onUnmounted(() => {
  dialog.value?.close()
})
</script>

<template>
  <Teleport to="body">
    <dialog
      ref="dialog"
      class="fixed inset-0 m-auto h-fit w-80 max-w-[calc(100vw-2rem)] rounded-2xl border border-line bg-surface p-4 text-foreground shadow-2xl"
      :aria-label="t('leave_or_end')"
      data-testid="hangup-choice"
      @cancel.prevent="emit('close')"
      @click.self="emit('close')"
    >
      <p class="mb-3 text-sm font-medium" data-testid="hangup-choice-title">
        {{ t('leave_or_end') }}
      </p>
      <p
        v-if="endError"
        class="mb-3 text-sm text-danger"
        data-testid="end-meeting-error"
      >
        {{ t('end_meeting_failed') }}
      </p>
      <div class="flex flex-col gap-2">
        <button
          class="rounded-xl border border-line bg-control px-3 py-2 text-left text-sm transition-colors hover:bg-control-hover disabled:cursor-not-allowed disabled:opacity-50"
          data-testid="leave-meeting"
          :disabled="ending"
          @click="emit('leave')"
        >
          {{ t('leave_meeting') }}
          <span class="block text-xs opacity-70">{{ t('leave_meeting_help') }}</span>
        </button>
        <button
          class="rounded-xl bg-rose-600 px-3 py-2 text-left text-sm text-white transition-colors hover:bg-rose-500 disabled:cursor-not-allowed disabled:opacity-50"
          data-testid="end-meeting-for-all"
          :disabled="ending"
          @click="emit('end')"
        >
          {{ t('end_meeting') }}
          <span class="block text-xs opacity-80">{{
            t('end_meeting_for_all_help')
          }}</span>
        </button>
        <button
          class="rounded-xl px-3 py-2 text-sm opacity-80 transition-colors hover:bg-control-hover disabled:cursor-not-allowed disabled:opacity-50"
          data-testid="cancel-hangup"
          :disabled="ending"
          @click="emit('close')"
        >
          {{ t('cancel') }}
        </button>
      </div>
    </dialog>
  </Teleport>
</template>
