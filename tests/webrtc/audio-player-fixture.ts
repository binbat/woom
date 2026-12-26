import { createApp, h, ref } from 'vue'
import Player from '../../webapp/components/player/player.vue'
import { deviceSpeaker, speakerStatus } from '../../webapp/store/atoms'

export { deviceSpeaker, speakerStatus }

export function mountAudioPlayer(
  stream: MediaStream,
  options: { muted?: boolean; audio?: boolean } = {}
) {
  const root = document.createElement('div')
  document.body.append(root)
  const remoteAudio = ref(options.audio ?? true)
  const app = createApp({
    setup() {
      return () =>
        h(Player, {
          stream,
          muted: options.muted ?? false,
          audio: remoteAudio.value,
          video: false,
          width: '300px',
          self: false,
        })
    },
  })
  app.mount(root)
  return {
    setRemoteAudio(enabled: boolean) {
      remoteAudio.value = enabled
    },
    unmount() {
      app.unmount()
      root.remove()
    },
  }
}
