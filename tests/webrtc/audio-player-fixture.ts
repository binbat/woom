import { createApp } from 'vue'
import Player from '../../webapp/components/player/player.vue'

export function mountAudioPlayer(stream: MediaStream) {
  const root = document.createElement('div')
  document.body.append(root)
  return createApp(Player, {
    stream,
    muted: false,
    audio: true,
    video: false,
    width: '300px',
    self: false,
  }).mount(root)
}
