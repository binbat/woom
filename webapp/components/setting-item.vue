<script setup lang="ts">
import { ref } from 'vue'
import SvgTip from './svg/tip.vue'

defineProps<{
  label: string
  tooltips?: string[]
}>()

const tooltipVisible = ref(false)
</script>

<template>
  <div class="rounded-xl px-3 py-3 transition-colors hover:bg-control-hover">
    <div class="flex flex-row flex-wrap items-center justify-between gap-2">
      <div class="flex min-w-0 flex-row items-center gap-1.5 pr-2">
        <label class="min-w-0 text-sm font-medium text-foreground">
          {{ label }}
        </label>
        <button
          v-if="tooltips"
          type="button"
          class="inline-grid size-6 shrink-0 place-items-center rounded-md bg-transparent transition-colors hover:bg-control-hover"
          :class="tooltipVisible ? 'text-indigo-400' : 'text-subtle'"
          :aria-expanded="tooltipVisible"
          @click="tooltipVisible = !tooltipVisible"
        >
          <SvgTip />
        </button>
      </div>
      <slot />
    </div>
    <div
      v-if="tooltips && tooltipVisible"
      class="mt-2 space-y-1 rounded-lg border border-line bg-control px-3 py-2 text-xs leading-relaxed text-muted"
    >
      <p v-for="(tip, index) in tooltips" :key="index" class="text-left">
        {{ tip }}
      </p>
    </div>
  </div>
</template>
