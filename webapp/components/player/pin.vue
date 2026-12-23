<script setup lang="ts">
import { t } from '../../lib/i18n'

defineProps<{ pinned?: boolean; name: string }>()
defineEmits<{ toggle: [] }>()
</script>

<template>
  <button
    type="button"
    class="absolute right-2 top-2 z-10 inline-grid h-8 w-8 place-items-center rounded-full bg-slate-950/70 text-white hover:bg-slate-800 focus-visible:outline-2 focus-visible:outline-indigo-400"
    :class="pinned ? 'ring-2 ring-indigo-400' : ''"
    :aria-label="t(pinned ? 'unpin_participant' : 'pin_participant', { name })"
    :data-tooltip="t(pinned ? 'unpin_participant' : 'pin_participant', { name })"
    :aria-pressed="!!pinned"
    data-testid="participant-pin"
    @click="$emit('toggle')"
  >
    <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
      <path d="m16 3 5 5-4 1-4 4-1 5-3-3-6 6 6-6-3-3 5-1 4-4z" />
    </svg>
  </button>
</template>
