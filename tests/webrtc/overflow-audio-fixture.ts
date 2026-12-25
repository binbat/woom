import { createApp } from 'vue'
import AudioOnlyRemote from '../../webapp/components/player/audio-only-remote.vue'
import { StreamState } from '../../webapp/lib/api'

export function mountAudioOnlyRemote() {
  const root = document.createElement('div')
  document.body.append(root)
  const app = createApp(AudioOnlyRemote, {
    streamId: 'overflow-stream',
    userStatus: {
      name: 'Overflow',
      state: StreamState.Connected,
      audio: true,
      video: true,
      screen: false,
    },
  })
  app.mount(root)
  return () => {
    app.unmount()
    root.remove()
  }
}
