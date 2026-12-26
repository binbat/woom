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

test('page gesture unlocks rejected autoplay, cleans up listeners, and resumes browser-paused audio', async ({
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
    let rejectFirst = true
    let useNativePlay = false
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) {
        audioElements.push(this)
        attempts++
        if (rejectFirst && attempts === 1) {
          return Promise.reject(new DOMException('Blocked', 'NotAllowedError'))
        }
        if (useNativePlay) {
          return originalPlay.call(this)
        }
      }
      return Promise.resolve()
    }
    const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms))
    try {
      const { mountAudioPlayer, speakerStatus } = (await import(
        fixtureUrl
      )) as typeof import('./audio-player-fixture')
      speakerStatus.value = true

      // Case 1: unmuted autoplay rejected -> page click unlocks once on same element
      const player1 = mountAudioPlayer(stream, { audio: true })
      await wait(50)
      const firstElement = audioElements[0]
      document.body.click()
      await wait(30)
      const attemptsAfterFirstClick = attempts
      const sameElementAfterClick = audioElements.at(-1) === firstElement
      document.body.click()
      await wait(30)
      const attemptsAfterSecondClick = attempts
      player1.unmount()

      // Case 2: unmounting before gesture removes window listeners
      attempts = 0
      const player2 = mountAudioPlayer(stream, { audio: true })
      await wait(50)
      player2.unmount()
      document.body.click()
      await wait(30)
      const attemptsAfterUnmountClick = attempts

      // Case 3: muted autoplay succeeds, remote unmutes, browser pauses -> gesture resumes
      attempts = 0
      audioElements.length = 0
      rejectFirst = false
      useNativePlay = true
      const player3 = mountAudioPlayer(stream, { audio: false })
      await wait(50)
      const pausedEl = audioElements[0]
      const initialPaused = pausedEl?.paused
      player3.setRemoteAudio(true)
      await wait(30)
      pausedEl.pause()
      await wait(30)
      const pausedAfterUnmute = pausedEl.paused
      const attemptsBeforeResume = attempts
      document.body.click()
      await wait(50)
      const attemptsAfterResume = attempts
      const sameElementAfterResume = audioElements.at(-1) === pausedEl
      const pausedAfterResume = pausedEl.paused
      const mutedAfterResume = pausedEl.muted
      player3.unmount()

      return {
        attemptsAfterFirstClick,
        sameElementAfterClick,
        attemptsAfterSecondClick,
        attemptsAfterUnmountClick,
        initialPaused,
        pausedAfterUnmute,
        attemptsBeforeResume,
        attemptsAfterResume,
        sameElementAfterResume,
        pausedAfterResume,
        mutedAfterResume,
      }
    } finally {
      HTMLMediaElement.prototype.play = originalPlay
      for (const track of stream.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/audio-player-fixture.ts`)

  expect(result).toEqual({
    attemptsAfterFirstClick: 2,
    sameElementAfterClick: true,
    attemptsAfterSecondClick: 2,
    attemptsAfterUnmountClick: 1,
    initialPaused: false,
    pausedAfterUnmute: true,
    attemptsBeforeResume: 1,
    attemptsAfterResume: 2,
    sameElementAfterResume: true,
    pausedAfterResume: false,
    mutedAfterResume: false,
  })
})
