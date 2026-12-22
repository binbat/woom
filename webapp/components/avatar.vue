<script setup lang="ts">
import { computed, ref, watch } from 'vue'

const props = defineProps<{
  name?: string
  avatar?: string
}>()

const failed = ref(false)
const initial = computed(() => (props.name || '?').charAt(0).toUpperCase())

watch(
  () => props.avatar,
  () => {
    failed.value = false
  }
)
</script>

<template>
  <span class="inline-grid place-items-center overflow-hidden rounded-full">
    <img
      v-if="avatar && !failed"
      :src="avatar"
      alt=""
      class="h-full w-full object-cover"
      data-testid="avatar-image"
      @error="failed = true"
    />
    <template v-else>{{ initial }}</template>
  </span>
</template>
