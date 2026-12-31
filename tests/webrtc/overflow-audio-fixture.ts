import { createApp, h, ref } from 'vue'
import AudioOnlyRemote from '../../webapp/components/player/audio-only-remote.vue'
import WhepPlayer from '../../webapp/components/player/whep-player.vue'
import { StreamState } from '../../webapp/lib/api'

export { speakerStatus } from '../../webapp/store/atoms'

const userStatus = {
  name: 'Overflow',
  state: StreamState.Connected,
  audioStartedAt: 1,
  videoStartedAt: 1,
  screen: false,
  screenStartedAt: 0,
}

export function mountAudioOnlyRemote(streamId = 'overflow-stream') {
  const root = document.createElement('div')
  document.body.append(root)
  const app = createApp(AudioOnlyRemote, {
    streamId,
    userStatus,
  })
  app.mount(root)
  return () => {
    app.unmount()
    root.remove()
  }
}

export function mountPromotionHost(
  streamId: string,
  initialVideoEnabled: boolean
) {
  const root = document.createElement('div')
  document.body.append(root)
  const promoted = ref(false)
  const videoEnabled = ref(initialVideoEnabled)
  const app = createApp({
    setup() {
      return () =>
        h('div', [
          promoted.value
            ? h(WhepPlayer, {
                streamId,
                userStatus,
                width: '320px',
                pinned: false,
                showScreen: true,
                videoEnabled: videoEnabled.value,
                videoOverridden: false,
              })
            : null,
          promoted.value
            ? null
            : h(AudioOnlyRemote, {
                streamId,
                userStatus,
              }),
        ])
    },
  })
  app.mount(root)
  return {
    promote() {
      promoted.value = true
    },
    demote() {
      promoted.value = false
    },
    unmount() {
      app.unmount()
      root.remove()
    },
  }
}
