<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from 'vue'

type Source = 'pointer' | 'focus'

const EDGE_MARGIN = 8
const OFFSET_ABOVE = 10
const OFFSET_BELOW = 8

const tooltipRef = ref<HTMLDivElement>()
const teleportHost = ref<Element | string>('body')
const visible = ref(false)
const positioned = ref(false)
const label = ref('')
const left = ref(0)
const top = ref(0)
const transform = ref('translate(-50%, -100%)')

let activeEl: HTMLElement | null = null
let activeSource: Source | null = null
let suppressedSelect: HTMLSelectElement | null = null
let lastPointer: { x: number; y: number } | null = null
let observer: MutationObserver | null = null
let positionVersion = 0

const tooltipStyle = computed(() => ({
  left: `${left.value}px`,
  top: `${top.value}px`,
  transform: transform.value,
  visibility: positioned.value ? ('visible' as const) : ('hidden' as const),
  backgroundColor: 'var(--color-tooltip)',
  color: 'var(--color-tooltip-foreground)',
  border: '1px solid var(--color-tooltip-border)',
  boxShadow: 'var(--shadow-tooltip)',
}))

const containsPoint = (rect: DOMRect, x: number, y: number) =>
  x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom

const getTopDialog = () => {
  const dialogs = document.querySelectorAll('dialog[open]')
  return dialogs.length ? dialogs[dialogs.length - 1] : null
}

const isValidCandidate = (el: HTMLElement | null): string | null => {
  if (!el?.isConnected || el === suppressedSelect) return null
  if (document.fullscreenElement && !document.fullscreenElement.contains(el)) {
    return null
  }
  const topDialog = getTopDialog()
  if (topDialog && !topDialog.contains(el)) return null
  if (
    !el.matches(':disabled') &&
    window.getComputedStyle(el).pointerEvents === 'none'
  ) {
    return null
  }
  const text = el.getAttribute('data-tooltip')?.trim()
  if (!text) return null
  const rect = el.getBoundingClientRect()
  if (rect.width <= 0 || rect.height <= 0) return null
  return text
}

const resolveCandidate = (
  target: EventTarget | null,
  clientX: number,
  clientY: number
): HTMLElement | null => {
  const element = target instanceof Element ? target : null
  let candidate = element?.closest('[data-tooltip]') as HTMLElement | null

  // Disabled icon buttons have pointer-events: none; check sibling targets inside .control-group.
  if (!candidate) {
    const group = element?.closest('.control-group')
    if (group) {
      for (const item of group.querySelectorAll<HTMLElement>(
        '[data-tooltip]'
      )) {
        const rect = item.getBoundingClientRect()
        if (
          rect.width > 0 &&
          rect.height > 0 &&
          containsPoint(rect, clientX, clientY)
        ) {
          candidate = item
          break
        }
      }
    }
  }

  return isValidCandidate(candidate) ? candidate : null
}

const disconnectObserver = () => {
  observer?.disconnect()
}

const clearActive = () => {
  positionVersion++
  disconnectObserver()
  activeEl = null
  activeSource = null
  visible.value = false
  positioned.value = false
  label.value = ''
}

const updatePosition = async (el: HTMLElement) => {
  const version = ++positionVersion
  const rect = el.getBoundingClientRect()
  const centerX = rect.left + rect.width / 2
  left.value = centerX
  top.value = rect.top - OFFSET_ABOVE
  transform.value = 'translate(-50%, -100%)'

  await nextTick()
  if (version !== positionVersion || activeEl !== el || !el.isConnected) return
  const tip = tooltipRef.value
  if (!tip) return

  const tipWidth = tip.offsetWidth
  const tipHeight = tip.offsetHeight
  const half = tipWidth / 2
  const minCenter = half + EDGE_MARGIN
  const maxCenter = Math.max(minCenter, window.innerWidth - half - EDGE_MARGIN)
  left.value = Math.min(Math.max(centerX, minCenter), maxCenter)

  if (rect.top - tipHeight - OFFSET_ABOVE < EDGE_MARGIN) {
    top.value = rect.bottom + OFFSET_BELOW
    transform.value = 'translate(-50%, 0)'
  } else {
    top.value = rect.top - OFFSET_ABOVE
    transform.value = 'translate(-50%, -100%)'
  }
  positioned.value = true
}

const observeActive = (el: HTMLElement) => {
  disconnectObserver()
  observer?.observe(el, {
    attributes: true,
    attributeFilter: ['data-tooltip', 'disabled', 'class', 'style'],
  })
}

const setActive = (el: HTMLElement, source: Source) => {
  const text = isValidCandidate(el)
  if (!text) {
    clearActive()
    return
  }

  const changedTarget = activeEl !== el
  const changedText = label.value !== text
  activeEl = el
  activeSource = source
  label.value = text
  visible.value = true

  if (changedTarget) {
    positioned.value = false
    observeActive(el)
  }
  if (changedTarget || changedText || !positioned.value) {
    void updatePosition(el)
  }
}

const syncActive = () => {
  if (!activeEl) return
  const text = isValidCandidate(activeEl)
  if (!text) {
    clearActive()
    return
  }
  if (activeSource === 'pointer' && lastPointer) {
    const rect = activeEl.getBoundingClientRect()
    if (!containsPoint(rect, lastPointer.x, lastPointer.y)) {
      clearActive()
      return
    }
  }
  label.value = text
  void updatePosition(activeEl)
}

const onPointerMoveOrOver = (e: PointerEvent) => {
  if (e.pointerType === 'touch') return
  lastPointer = { x: e.clientX, y: e.clientY }

  if (suppressedSelect) {
    const rect = suppressedSelect.getBoundingClientRect()
    if (
      !suppressedSelect.isConnected ||
      !containsPoint(rect, e.clientX, e.clientY)
    ) {
      suppressedSelect = null
    }
  }

  const candidate = resolveCandidate(e.target, e.clientX, e.clientY)
  if (candidate) {
    setActive(candidate, 'pointer')
  } else if (activeSource === 'pointer') {
    clearActive()
  }
}

const onPointerDown = (e: PointerEvent) => {
  if (e.pointerType === 'touch') {
    clearActive()
    return
  }
  const select = (e.target instanceof Element ? e.target : null)?.closest(
    'select'
  ) as HTMLSelectElement | null
  if (select) {
    suppressedSelect = select
    clearActive()
  }
}

const onClick = () => {
  window.requestAnimationFrame(() => {
    syncActive()
  })
}

const onFocusIn = (e: FocusEvent) => {
  const el = (e.target instanceof Element ? e.target : null)?.closest(
    '[data-tooltip]'
  ) as HTMLElement | null
  if (!el) return
  let focusVisible: boolean
  try {
    focusVisible = el.matches(':focus-visible')
  } catch {
    focusVisible = false
  }
  if (focusVisible) setActive(el, 'focus')
}

const onFocusOut = () => {
  if (activeSource === 'focus') clearActive()
}

const onKeyDown = (e: KeyboardEvent) => {
  if (e.key === 'Escape') clearActive()
}

const onBlurOrLeave = () => {
  clearActive()
}

const onResizeOrScroll = () => {
  syncActive()
}

const onFullscreenChange = () => {
  teleportHost.value = document.fullscreenElement || 'body'
  syncActive()
}

onMounted(() => {
  observer = new MutationObserver(() => {
    syncActive()
  })
  window.addEventListener('pointermove', onPointerMoveOrOver, { passive: true })
  window.addEventListener('pointerover', onPointerMoveOrOver, { passive: true })
  window.addEventListener('pointerdown', onPointerDown, true)
  window.addEventListener('click', onClick)
  window.addEventListener('focusin', onFocusIn)
  window.addEventListener('focusout', onFocusOut)
  window.addEventListener('keydown', onKeyDown)
  window.addEventListener('resize', onResizeOrScroll, { passive: true })
  window.addEventListener('scroll', onResizeOrScroll, {
    capture: true,
    passive: true,
  })
  window.addEventListener('blur', onBlurOrLeave)
  document.documentElement.addEventListener('pointerleave', onBlurOrLeave)
  document.addEventListener('fullscreenchange', onFullscreenChange)
})

onUnmounted(() => {
  clearActive()
  observer = null
  window.removeEventListener('pointermove', onPointerMoveOrOver)
  window.removeEventListener('pointerover', onPointerMoveOrOver)
  window.removeEventListener('pointerdown', onPointerDown, true)
  window.removeEventListener('click', onClick)
  window.removeEventListener('focusin', onFocusIn)
  window.removeEventListener('focusout', onFocusOut)
  window.removeEventListener('keydown', onKeyDown)
  window.removeEventListener('resize', onResizeOrScroll)
  window.removeEventListener('scroll', onResizeOrScroll, true)
  window.removeEventListener('blur', onBlurOrLeave)
  document.documentElement.removeEventListener('pointerleave', onBlurOrLeave)
  document.removeEventListener('fullscreenchange', onFullscreenChange)
})
</script>

<template>
  <Teleport :to="teleportHost">
    <div
      v-if="visible && label"
      ref="tooltipRef"
      role="tooltip"
      data-testid="control-tooltip"
      class="pointer-events-none fixed z-50 max-w-xs whitespace-nowrap rounded-lg px-2.5 py-1.5 text-xs font-medium leading-none backdrop-blur-md"
      :style="tooltipStyle"
    >
      {{ label }}
    </div>
  </Teleport>
</template>
