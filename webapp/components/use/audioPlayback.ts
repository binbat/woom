import {
  computed,
  type MaybeRefOrGetter,
  onScopeDispose,
  toValue,
  watch,
} from 'vue'
import { deviceSpeaker, speakerStatus } from '../../store/atoms'

export interface AudioPlaybackOptions {
  stream: MaybeRefOrGetter<MediaStream>
  remoteAudio?: MaybeRefOrGetter<boolean | undefined>
  disabled?: MaybeRefOrGetter<boolean | undefined>
  localMuted?: MaybeRefOrGetter<boolean | undefined>
}

const GESTURE_EVENTS = ['click', 'keydown', 'touchend'] as const

const normalizeSinkId = (deviceId: string) =>
  deviceId && deviceId !== 'none' ? deviceId : ''

export function useAudioPlayback(options: AudioPlaybackOptions) {
  const audioTrack = computed(() => toValue(options.stream).getAudioTracks()[0])
  const disabled = computed(() => Boolean(toValue(options.disabled)))
  const playbackMuted = computed(
    () =>
      disabled.value ||
      !speakerStatus.value ||
      Boolean(toValue(options.localMuted))
  )
  const elementMuted = computed(
    () => playbackMuted.value || toValue(options.remoteAudio) === false
  )
  const sinkId = computed(() => normalizeSinkId(deviceSpeaker.value))

  let audioEl: HTMLAudioElement | undefined
  let boundTrack: MediaStreamTrack | undefined
  let playAttempt = 0
  let needsResume = false
  let nativePlaying = false
  let gestureArmed = false

  const onUserGesture = () => {
    if (!audioEl || elementMuted.value) return
    if (needsResume || (nativePlaying && audioEl.paused)) {
      audioEl.muted = false
      attemptPlay()
    } else {
      disarmGestureUnlock()
    }
  }

  const armGestureUnlock = () => {
    if (gestureArmed) return
    gestureArmed = true
    for (const eventName of GESTURE_EVENTS) {
      window.addEventListener(eventName, onUserGesture)
    }
  }

  const disarmGestureUnlock = () => {
    if (!gestureArmed) return
    gestureArmed = false
    for (const eventName of GESTURE_EVENTS) {
      window.removeEventListener(eventName, onUserGesture)
    }
  }

  const teardown = () => {
    disarmGestureUnlock()
    const el = audioEl
    audioEl = undefined
    boundTrack = undefined
    playAttempt++
    needsResume = false
    nativePlaying = false
    if (el) {
      el.pause()
      el.srcObject = null
      el.remove()
    }
  }

  const attemptPlay = () => {
    const el = audioEl
    if (!el) return
    const attempt = ++playAttempt
    needsResume = false
    nativePlaying = false
    disarmGestureUnlock()
    void el
      .play()
      .then(() => {
        if (audioEl !== el || playAttempt !== attempt) return
        if (!el.paused) nativePlaying = true
      })
      .catch(() => {
        if (audioEl !== el || playAttempt !== attempt) return
        needsResume = true
        if (!elementMuted.value) armGestureUnlock()
      })
  }

  watch(
    [audioTrack, disabled],
    ([track, isDisabled]) => {
      if (isDisabled || !track) {
        teardown()
        return
      }
      if (!audioEl) {
        const el = document.createElement('audio')
        el.autoplay = true
        el.addEventListener('pause', () => {
          if (audioEl !== el || !el.paused || el.ended) return
          nativePlaying = false
          needsResume = true
          if (!elementMuted.value) armGestureUnlock()
        })
        audioEl = el
        if (el.setSinkId && sinkId.value) {
          void el.setSinkId(sinkId.value).catch(() => {})
        }
      }
      if (boundTrack !== track) {
        boundTrack = track
        audioEl.srcObject = new MediaStream([track])
        audioEl.muted = elementMuted.value
        attemptPlay()
      }
    },
    { immediate: true }
  )

  watch(elementMuted, muted => {
    if (!audioEl) return
    audioEl.muted = muted
    if (muted) {
      disarmGestureUnlock()
      return
    }
    if (needsResume || (nativePlaying && audioEl.paused)) {
      attemptPlay()
    }
  })

  watch(sinkId, nextSink => {
    if (audioEl?.setSinkId) {
      void audioEl.setSinkId(nextSink).catch(() => {})
    }
  })

  onScopeDispose(teardown)

  return {
    audioTrack,
    playbackMuted,
  }
}
