<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { t } from '../lib/i18n'
import MobileSheet from './mobile-sheet.vue'
import useMediaQuery from './use/mediaQuery'

const props = defineProps<{
  kind: 'chat' | 'members'
}>()

const emit = defineEmits<{
  close: []
}>()

const media = window.matchMedia('(max-width: 1023px)')
const compact = ref(media.matches)
const update = () => {
  compact.value = media.matches
}

// short landscape: a right-side drawer (Meet/Tencent style) instead of a
// bottom sheet, which would cover almost the whole short screen
const phoneLandscape = useMediaQuery(
  '(orientation: landscape) and (max-height: 500px)'
)
const drawer = computed(() => compact.value && phoneLandscape.value)

// swipe right to dismiss the drawer; vertical scrolling stays native
const DISMISS_DRAG_PX = 96
const dragX = ref(0)
let dragStartX = 0
let dragStartY = 0
let pending = false
let dragging = false

const onDrawerPointerDown = (event: PointerEvent) => {
  if (event.pointerType === 'mouse' && event.button !== 0) return
  pending = true
  dragging = false
  dragStartX = event.clientX
  dragStartY = event.clientY
}
const onDrawerPointerMove = (event: PointerEvent) => {
  if (!pending && !dragging) return
  const dx = event.clientX - dragStartX
  const dy = event.clientY - dragStartY
  if (!dragging) {
    if (Math.abs(dy) > 12 && Math.abs(dy) > Math.abs(dx)) {
      pending = false
      return
    }
    if (dx < 12 || Math.abs(dx) < Math.abs(dy) * 1.5) return
    dragging = true
    ;(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId)
  }
  // coalesced moves can collapse the whole gesture into one event, so the
  // engaging move must also count towards the drag distance
  dragX.value = Math.max(0, dx)
}
const onDrawerPointerEnd = (event: PointerEvent) => {
  const dx = event.clientX - dragStartX
  if (dragging && Math.max(dragX.value, dx) > DISMISS_DRAG_PX) emit('close')
  dragX.value = 0
  dragging = false
  pending = false
}

onMounted(() => {
  media.addEventListener('change', update)
})

onUnmounted(() => {
  media.removeEventListener('change', update)
})
</script>

<template>
  <div v-if="!compact" class="w-80 shrink-0 py-4 pr-4" :data-testid="`${props.kind}-panel`">
    <slot />
  </div>
  <Teleport v-else-if="drawer" to="body">
    <div
      class="fixed inset-0 z-40 bg-black/40"
      data-testid="panel-scrim"
      @click="emit('close')"
    ></div>
    <aside
      class="panel-drawer fixed inset-y-0 right-0 z-40 flex w-[min(20rem,62%)] flex-col border-l border-line bg-surface shadow-2xl"
      :style="{
        paddingTop: 'env(safe-area-inset-top, 0px)',
        paddingRight: 'env(safe-area-inset-right, 0px)',
        paddingBottom: 'env(safe-area-inset-bottom, 0px)',
        transform: dragX > 0 ? `translateX(${dragX}px)` : '',
      }"
      :aria-label="props.kind === 'chat' ? t('chat') : t('members')"
      :data-testid="`${props.kind}-panel`"
      @pointerdown="onDrawerPointerDown"
      @pointermove="onDrawerPointerMove"
      @pointerup="onDrawerPointerEnd"
      @pointercancel="onDrawerPointerEnd"
    >
      <slot />
    </aside>
  </Teleport>
  <MobileSheet
    v-else
    :test-id="`${props.kind}-panel`"
    :label="props.kind === 'chat' ? t('chat') : t('members')"
    :size="props.kind"
    @close="emit('close')"
  >
    <slot />
  </MobileSheet>
</template>

<style scoped>
.panel-drawer {
  animation: panel-drawer-in 160ms ease-out;
  touch-action: pan-y;
}
@keyframes panel-drawer-in {
  from {
    transform: translateX(100%);
  }
}
</style>
