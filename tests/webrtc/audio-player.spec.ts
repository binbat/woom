import { expect, test } from '@playwright/test'

test('video mute events do not silence a remote audio track', async ({
  page,
}) => {
  await page.route('**/__audio-player', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.goto('/__audio-player')
  const result = await page.evaluate(async fixtureUrl => {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
    const audioElements: HTMLAudioElement[] = []
    const originalPlay = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) audioElements.push(this)
      return Promise.resolve()
    }
    try {
      const { mountAudioPlayer } = (await import(
        fixtureUrl
      )) as typeof import('./audio-player-fixture')
      mountAudioPlayer(stream)
      await new Promise(resolve => setTimeout(resolve, 50))
      const initialMuted = audioElements.at(-1)?.muted
      document.querySelector('video')?.dispatchEvent(new Event('volumechange'))
      await new Promise(resolve => setTimeout(resolve, 50))
      return {
        initialMuted,
        afterVideoVolumeChange: audioElements.at(-1)?.muted,
      }
    } finally {
      HTMLMediaElement.prototype.play = originalPlay
      for (const track of stream.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/audio-player-fixture.ts`)

  expect(result).toEqual({
    initialMuted: false,
    afterVideoVolumeChange: false,
  })
})
