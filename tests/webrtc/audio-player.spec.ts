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
      const player = mountAudioPlayer(stream)
      await new Promise(resolve => setTimeout(resolve, 50))
      const initialMuted = audioElements.at(-1)?.muted
      document.querySelector('video')?.dispatchEvent(new Event('volumechange'))
      await new Promise(resolve => setTimeout(resolve, 50))
      const afterVideoVolumeChange = audioElements.at(-1)?.muted
      player.unmount()
      return {
        audioElementCount: audioElements.length,
        initialMuted,
        afterVideoVolumeChange,
      }
    } finally {
      HTMLMediaElement.prototype.play = originalPlay
      for (const track of stream.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/audio-player-fixture.ts`)

  expect(result).toEqual({
    audioElementCount: 1,
    initialMuted: false,
    afterVideoVolumeChange: false,
  })
})

test('mute, remote audio, speaker toggle, and sink updates reuse one audio element and preserve local mute', async ({
  page,
}) => {
  await page.route('**/__audio-player', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.goto('/__audio-player')
  const result = await page.evaluate(async fixtureUrl => {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
    const audioElements: HTMLAudioElement[] = []
    const sinkCalls: string[] = []
    const originalPlay = HTMLMediaElement.prototype.play
    const originalSetSinkId = (
      HTMLMediaElement.prototype as HTMLMediaElement & {
        setSinkId?: (id: string) => Promise<void>
      }
    ).setSinkId
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) audioElements.push(this)
      return Promise.resolve()
    }
    ;(
      HTMLMediaElement.prototype as HTMLMediaElement & {
        setSinkId: (id: string) => Promise<void>
      }
    ).setSinkId = async function (id: string) {
      if (this instanceof HTMLAudioElement) sinkCalls.push(id)
    }
    try {
      const { deviceSpeaker, mountAudioPlayer, speakerStatus } = (await import(
        fixtureUrl
      )) as typeof import('./audio-player-fixture')
      deviceSpeaker.value = ''
      speakerStatus.value = true

      const mutedPlayer = mountAudioPlayer(stream, { muted: true })
      await new Promise(resolve => setTimeout(resolve, 20))
      const countWhenDisabled = audioElements.length
      mutedPlayer.unmount()

      const player = mountAudioPlayer(stream)
      const waitTick = () => new Promise(resolve => setTimeout(resolve, 20))
      await waitTick()
      const el = audioElements[0]
      const initialMuted = el?.muted

      player.setRemoteAudio(false)
      await waitTick()
      const remoteOffMuted = el?.muted

      player.setRemoteAudio(true)
      await waitTick()
      const remoteOnMuted = el?.muted

      const muteButton = document.querySelector(
        '[data-testid="player-mute-toggle"]'
      ) as HTMLButtonElement | null
      muteButton?.click()
      await waitTick()
      const localMuted = el?.muted

      speakerStatus.value = false
      await waitTick()
      const globalOffMuted = el?.muted

      speakerStatus.value = true
      await waitTick()
      const globalOnPreservesLocalMuted = el?.muted

      deviceSpeaker.value = 'usb-headset'
      await waitTick()
      deviceSpeaker.value = 'none'
      await waitTick()

      player.unmount()
      return {
        countWhenDisabled,
        audioElementCount: audioElements.length,
        initialMuted,
        remoteOffMuted,
        remoteOnMuted,
        localMuted,
        globalOffMuted,
        globalOnPreservesLocalMuted,
        sinkCalls,
      }
    } finally {
      HTMLMediaElement.prototype.play = originalPlay
      if (originalSetSinkId) {
        ;(
          HTMLMediaElement.prototype as HTMLMediaElement & {
            setSinkId?: (id: string) => Promise<void>
          }
        ).setSinkId = originalSetSinkId
      } else {
        delete (
          HTMLMediaElement.prototype as Partial<
            HTMLMediaElement & { setSinkId: (id: string) => Promise<void> }
          >
        ).setSinkId
      }
      for (const track of stream.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/audio-player-fixture.ts`)

  expect(result).toEqual({
    countWhenDisabled: 0,
    audioElementCount: 1,
    initialMuted: false,
    remoteOffMuted: true,
    remoteOnMuted: false,
    localMuted: true,
    globalOffMuted: true,
    globalOnPreservesLocalMuted: true,
    sinkCalls: ['usb-headset', ''],
  })
})

test('unmuting retries a rejected autoplay attempt on the same audio element', async ({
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
    let attempts = 0
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) {
        audioElements.push(this)
        attempts++
        if (attempts === 1) {
          return Promise.reject(new DOMException('Blocked', 'NotAllowedError'))
        }
      }
      return Promise.resolve()
    }
    try {
      const { mountAudioPlayer } = (await import(
        fixtureUrl
      )) as typeof import('./audio-player-fixture')
      const player = mountAudioPlayer(stream)
      await new Promise(resolve => setTimeout(resolve, 50))
      const firstElement = audioElements[0]
      const button = document.querySelector(
        '[data-testid="player-mute-toggle"]'
      ) as HTMLButtonElement
      button.click()
      await new Promise(resolve => setTimeout(resolve, 20))
      button.click()
      await new Promise(resolve => setTimeout(resolve, 20))
      const sameElement = audioElements.at(-1) === firstElement
      const audioMuted = firstElement?.muted
      player.unmount()
      return { attempts, sameElement, audioMuted }
    } finally {
      HTMLMediaElement.prototype.play = originalPlay
      for (const track of stream.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/audio-player-fixture.ts`)

  expect(result).toEqual({
    attempts: 2,
    sameElement: true,
    audioMuted: false,
  })
})
