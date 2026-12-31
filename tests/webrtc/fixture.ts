import { createApp } from 'vue'
import WhepPlayer from '../../webapp/components/player/whep-player.vue'
import { StreamState } from '../../webapp/lib/api'

export function mountPlayer() {
  const root = document.createElement('div')
  document.body.append(root)
  return createApp(WhepPlayer, {
    streamId: 'test-stream',
    userStatus: {
      name: 'Publisher',
      state: StreamState.Connected,
      audioStartedAt: 1,
      videoStartedAt: 1,
      screen: false,
      screenStartedAt: 0,
    },
    width: '400px',
    videoEnabled: true,
    videoOverridden: false,
  }).mount(root)
}
