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
  let playRejected = false

  const teardown = () => {
    const el = audioEl
    audioEl = undefined
    boundTrack = undefined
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
    playRejected = false
    void el.play().catch(() => {
      if (audioEl === el && playAttempt === attempt) playRejected = true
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
    if (!muted && playRejected) attemptPlay()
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
