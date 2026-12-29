<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { t } from '../lib/i18n'

withDefaults(
  defineProps<{
    testId: string
    label: string
    size?: 'auto' | 'members' | 'chat'
  }>(),
  { size: 'auto' }
)

const emit = defineEmits<{
  close: []
}>()

const dialog = ref<HTMLDialogElement>()

// swipe-down-to-dismiss: drag the handle (or tap it) to close the sheet
const DISMISS_DRAG_PX = 96
const FLICK_DISMISS_PX = 64
const FLICK_VELOCITY_PX_PER_MS = 0.5

const dragOffset = ref(0)
const dragging = ref(false)
let dragStartY = 0
let dragLastY = 0
let dragLastAt = 0
let dragVelocity = 0
let didDrag = false

const sheetStyle = computed(() => ({
  maxHeight: 'calc(100dvh - env(safe-area-inset-top, 0px) - 16px)',
  transform: dragOffset.value > 0 ? `translateY(${dragOffset.value}px)` : '',
  transition: dragging.value ? 'none' : 'transform 160ms ease-out',
}))

const onHandlePointerDown = (event: PointerEvent) => {
  if (event.pointerType === 'mouse' && event.button !== 0) return
  dragging.value = true
  didDrag = false
  dragStartY = event.clientY
  dragLastY = event.clientY
  dragLastAt = Date.now()
  dragVelocity = 0
  ;(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId)
}
const onHandlePointerMove = (event: PointerEvent) => {
  if (!dragging.value) return
  const now = Date.now()
  const dt = now - dragLastAt
  if (dt > 0) dragVelocity = (event.clientY - dragLastY) / dt
  dragLastY = event.clientY
  dragLastAt = now
  dragOffset.value = Math.max(0, event.clientY - dragStartY)
  if (dragOffset.value > 4) didDrag = true
}
const onHandlePointerEnd = () => {
  if (!dragging.value) return
  dragging.value = false
  if (
    dragOffset.value > DISMISS_DRAG_PX ||
    (dragOffset.value > FLICK_DISMISS_PX &&
      dragVelocity > FLICK_VELOCITY_PX_PER_MS)
  ) {
    emit('close')
  } else {
    dragOffset.value = 0
  }
}
const onHandleClick = () => {
  if (didDrag) {
    didDrag = false
    return
  }
  emit('close')
}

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
      class="fixed inset-x-0 bottom-0 top-auto m-0 flex w-full max-w-none flex-col overflow-hidden rounded-t-3xl border border-line border-b-0 bg-surface p-0 pb-[env(safe-area-inset-bottom)] text-foreground shadow-2xl"
      :class="size === 'chat' || size === 'members' ? 'h-[85dvh]' : 'max-h-[75dvh]'"
      :style="sheetStyle"
      :aria-label="label"
      :data-testid="testId"
      @cancel.prevent="emit('close')"
      @click.self="emit('close')"
    >
      <button
        type="button"
        class="grid h-6 w-full shrink-0 cursor-grab touch-none place-items-center rounded-t-3xl text-muted transition-colors hover:text-foreground active:cursor-grabbing"
        :aria-label="t('close_panel')"
        data-testid="sheet-drag-handle"
        @click="onHandleClick"
        @pointerdown="onHandlePointerDown"
        @pointermove="onHandlePointerMove"
        @pointerup="onHandlePointerEnd"
        @pointercancel="onHandlePointerEnd"
      >
        <span class="h-1.5 w-10 rounded-full bg-current opacity-40"></span>
      </button>
      <div class="flex min-h-0 flex-1 flex-col">
        <slot />
      </div>
    </dialog>
  </Teleport>
</template>

<style scoped>
dialog::backdrop {
  background: rgb(0 0 0 / 65%);
  backdrop-filter: blur(2px);
}
</style>
