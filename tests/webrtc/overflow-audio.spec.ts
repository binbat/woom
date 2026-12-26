import { expect, test } from '@playwright/test'

test('overflow remote mounts an audio-only unmuted WHEP subscription without AudioContext or video DOM', async ({
  page,
}) => {
  await page.route('**/__overflow-audio', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.goto('/__overflow-audio')
  const result = await page.evaluate(async fixtureUrl => {
    const NativePeer = RTCPeerConnection
    const NativeAudioContext = window.AudioContext
    const media = await navigator.mediaDevices.getUserMedia({
      audio: true,
      video: true,
    })
    const clients: RTCPeerConnection[] = []
    const servers: RTCPeerConnection[] = []
    const audioElements: HTMLAudioElement[] = []
    let whepPosts = 0
    let audioContextCount = 0
    let audioPlayAttempts = 0
    const originalPlay = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) {
        audioElements.push(this)
        audioPlayAttempts++
        if (audioPlayAttempts === 1) {
          return Promise.reject(new DOMException('Blocked', 'NotAllowedError'))
        }
      }
      return Promise.resolve()
    }
    window.AudioContext = class extends NativeAudioContext {
      constructor(contextOptions?: AudioContextOptions) {
        super(contextOptions)
        audioContextCount++
      }
    }
    window.RTCPeerConnection = class extends NativePeer {
      constructor(configuration?: RTCConfiguration) {
        super(configuration)
        clients.push(this)
      }
    }
    const nativeFetch = window.fetch
    window.fetch = async (input, init) => {
      const url = String(input)
      if (url === '/log') return new Response(null, { status: 204 })
      if (
        !url.includes('/whep/overflow-stream') &&
        !url.includes('/session/overflow')
      )
        return nativeFetch(input, init)
      if (init?.method !== 'POST') return new Response(null, { status: 204 })
      whepPosts++
      const server = new NativePeer()
      servers.push(server)
      const client = clients[clients.length - 1]
      client.addEventListener('icecandidate', event => {
        if (event.candidate)
          void server.addIceCandidate(event.candidate).catch(() => {})
      })
      await server.setRemoteDescription({
        type: 'offer',
        sdp: String(init.body),
      })
      for (const track of media.getAudioTracks()) {
        server.addTrack(track, media)
      }
      const answer = await server.createAnswer()
      await server.setLocalDescription(answer)
      await new Promise<void>(resolve => {
        if (server.iceGatheringState === 'complete') {
          resolve()
          return
        }
        server.addEventListener('icegatheringstatechange', () => {
          if (server.iceGatheringState === 'complete') resolve()
        })
      })
      return new Response(server.localDescription?.sdp ?? '', {
        status: 201,
        headers: {
          'Content-Type': 'application/sdp',
          Location: '/session/overflow-1',
        },
      })
    }

    try {
      const { mountAudioOnlyRemote, speakerStatus } = (await import(
        fixtureUrl
      )) as typeof import('./overflow-audio-fixture')
      speakerStatus.value = true
      const unmount = mountAudioOnlyRemote()
      const deadline = Date.now() + 10_000
      while (
        Date.now() < deadline &&
        (clients.length === 0 ||
          clients[0].connectionState !== 'connected' ||
          audioElements.length === 0)
      ) {
        await new Promise(resolve => setTimeout(resolve, 50))
      }
      speakerStatus.value = false
      await new Promise(resolve => setTimeout(resolve, 50))
      speakerStatus.value = true
      await new Promise(resolve => setTimeout(resolve, 50))
      const client = clients[0]
      const transceiverKinds = client
        .getTransceivers()
        .map(t => ({ kind: t.receiver.track.kind, direction: t.direction }))
      const stateBeforeUnmount = client.connectionState
      const audioMuted = audioElements.at(-1)?.muted
      const hasTestId =
        document.querySelector('[data-testid="audio-only-remote"]') !== null
      const videoElementCount = document.querySelectorAll('video').length
      const singleAudioElement = audioElements.every(
        element => element === audioElements[0]
      )
      unmount()
      await new Promise(resolve => setTimeout(resolve, 50))
      return {
        whepPosts,
        audioContextCount,
        audioPlayAttempts,
        singleAudioElement,
        videoElementCount,
        transceiverKinds,
        stateBeforeUnmount,
        audioMuted,
        hasTestId,
        signalingStateAfterUnmount: client.signalingState,
      }
    } finally {
      window.fetch = nativeFetch
      window.AudioContext = NativeAudioContext
      window.RTCPeerConnection = NativePeer
      HTMLMediaElement.prototype.play = originalPlay
      for (const peer of servers) peer.close()
      for (const peer of clients) peer.close()
      for (const track of media.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/overflow-audio-fixture.ts`)

  expect(result).toEqual({
    whepPosts: 1,
    audioContextCount: 0,
    audioPlayAttempts: 2,
    singleAudioElement: true,
    videoElementCount: 0,
    transceiverKinds: [{ kind: 'audio', direction: 'recvonly' }],
    stateBeforeUnmount: 'connected',
    audioMuted: false,
    hasTestId: true,
    signalingStateAfterUnmount: 'closed',
  })
})

test('promoting and demoting overflow remote preserves audio-only session and avoids duplicate video signaling', async ({
  page,
}) => {
  await page.route('**/__overflow-audio', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.goto('/__overflow-audio')
  const result = await page.evaluate(async fixtureUrl => {
    const NativePeer = RTCPeerConnection
    const media = await navigator.mediaDevices.getUserMedia({
      audio: true,
      video: true,
    })
    const clients: RTCPeerConnection[] = []
    const servers: RTCPeerConnection[] = []
    const postsByStream: Record<string, number> = {}
    const offersByStream: Record<string, boolean[]> = {}
    const originalPlay = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = () => Promise.resolve()
    window.RTCPeerConnection = class extends NativePeer {
      constructor(configuration?: RTCConfiguration) {
        super(configuration)
        clients.push(this)
      }
    }
    const nativeFetch = window.fetch
    window.fetch = async (input, init) => {
      const url = String(input)
      if (url === '/log') return new Response(null, { status: 204 })
      const match = url.match(/\/whep\/([^?]+)/)
      if (!match && !url.includes('/session/promote'))
        return nativeFetch(input, init)
      if (init?.method !== 'POST') return new Response(null, { status: 204 })
      const streamId = match?.[1] ?? 'unknown'
      postsByStream[streamId] = (postsByStream[streamId] ?? 0) + 1
      const hasVideo = String(init.body).includes('m=video')
      offersByStream[streamId] = [...(offersByStream[streamId] ?? []), hasVideo]
      const server = new NativePeer()
      servers.push(server)
      const client = clients[clients.length - 1]
      client.addEventListener('icecandidate', event => {
        if (event.candidate)
          void server.addIceCandidate(event.candidate).catch(() => {})
      })
      await server.setRemoteDescription({
        type: 'offer',
        sdp: String(init.body),
      })
      for (const track of media.getAudioTracks()) {
        server.addTrack(track, media)
      }
      if (String(init.body).includes('m=video')) {
        for (const track of media.getVideoTracks()) {
          server.addTrack(track, media)
        }
      }
      const answer = await server.createAnswer()
      await server.setLocalDescription(answer)
      await new Promise<void>(resolve => {
        if (server.iceGatheringState === 'complete') {
          resolve()
          return
        }
        server.addEventListener('icegatheringstatechange', () => {
          if (server.iceGatheringState === 'complete') resolve()
        })
      })
      return new Response(server.localDescription?.sdp ?? '', {
        status: 201,
        headers: {
          'Content-Type': 'application/sdp',
          Location: `/session/promote-${clients.length}`,
        },
      })
    }

    const waitConnected = async (index: number) => {
      const deadline = Date.now() + 10_000
      while (
        Date.now() < deadline &&
        clients[index]?.connectionState !== 'connected'
      ) {
        await new Promise(resolve => setTimeout(resolve, 50))
      }
    }

    try {
      const { mountPromotionHost } = (await import(
        fixtureUrl
      )) as typeof import('./overflow-audio-fixture')

      const audioHost = mountPromotionHost('promote-audio', false)
      await waitConnected(0)
      audioHost.promote()
      await new Promise(resolve => setTimeout(resolve, 150))
      const audioOnlyStateAfterPromote = clients[0]?.connectionState
      audioHost.demote()
      await new Promise(resolve => setTimeout(resolve, 150))
      const audioOnlyStateAfterDemote = clients[0]?.connectionState
      audioHost.unmount()
      await new Promise(resolve => setTimeout(resolve, 50))
      const audioOnlySignalingAfterUnmount = clients[0]?.signalingState

      const videoStartIndex = clients.length
      const videoHost = mountPromotionHost('promote-video', true)
      await waitConnected(videoStartIndex)
      videoHost.promote()
      await waitConnected(videoStartIndex + 1)
      await new Promise(resolve => setTimeout(resolve, 150))
      videoHost.demote()
      await waitConnected(videoStartIndex + 2)
      await new Promise(resolve => setTimeout(resolve, 150))
      videoHost.unmount()
      await new Promise(resolve => setTimeout(resolve, 50))
      const videoSignalingAfterUnmount = clients.at(-1)?.signalingState

      return {
        audioOnlyStateAfterPromote,
        audioOnlyStateAfterDemote,
        audioOnlySignalingAfterUnmount,
        audioPosts: postsByStream['promote-audio'],
        audioOffersHaveVideo: offersByStream['promote-audio'],
        videoPosts: postsByStream['promote-video'],
        videoOffersHaveVideo: offersByStream['promote-video'],
        videoSignalingAfterUnmount,
      }
    } finally {
      window.fetch = nativeFetch
      window.RTCPeerConnection = NativePeer
      HTMLMediaElement.prototype.play = originalPlay
      for (const peer of servers) peer.close()
      for (const peer of clients) peer.close()
      for (const track of media.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/overflow-audio-fixture.ts`)

  expect(result).toEqual({
    audioOnlyStateAfterPromote: 'connected',
    audioOnlyStateAfterDemote: 'connected',
    audioOnlySignalingAfterUnmount: 'closed',
    audioPosts: 1,
    audioOffersHaveVideo: [false],
    videoPosts: 3,
    videoOffersHaveVideo: [false, true, false],
    videoSignalingAfterUnmount: 'closed',
  })
})

test('overflow audio unlocks rejected autoplay and recovers from unexpected pause on page gesture', async ({
  page,
}) => {
  await page.route('**/__overflow-audio', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.goto('/__overflow-audio')
  const result = await page.evaluate(async fixtureUrl => {
    const NativePeer = RTCPeerConnection
    const media = await navigator.mediaDevices.getUserMedia({ audio: true })
    const clients: RTCPeerConnection[] = []
    const servers: RTCPeerConnection[] = []
    const audioElements: HTMLAudioElement[] = []
    let audioPlayAttempts = 0
    const originalPlay = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) {
        audioElements.push(this)
        audioPlayAttempts++
        if (audioPlayAttempts === 1) {
          return Promise.reject(new DOMException('Blocked', 'NotAllowedError'))
        }
        return originalPlay.call(this)
      }
      return Promise.resolve()
    }
    window.RTCPeerConnection = class extends NativePeer {
      constructor(configuration?: RTCConfiguration) {
        super(configuration)
        clients.push(this)
      }
    }
    const nativeFetch = window.fetch
    window.fetch = async (input, init) => {
      const url = String(input)
      if (url === '/log') return new Response(null, { status: 204 })
      if (
        !url.includes('/whep/overflow-stream') &&
        !url.includes('/session/overflow')
      )
        return nativeFetch(input, init)
      if (init?.method !== 'POST') return new Response(null, { status: 204 })
      const server = new NativePeer()
      servers.push(server)
      const client = clients[clients.length - 1]
      client.addEventListener('icecandidate', event => {
        if (event.candidate)
          void server.addIceCandidate(event.candidate).catch(() => {})
      })
      await server.setRemoteDescription({
        type: 'offer',
        sdp: String(init.body),
      })
      for (const track of media.getAudioTracks()) {
        server.addTrack(track, media)
      }
      const answer = await server.createAnswer()
      await server.setLocalDescription(answer)
      await new Promise<void>(resolve => {
        if (server.iceGatheringState === 'complete') {
          resolve()
          return
        }
        server.addEventListener('icegatheringstatechange', () => {
          if (server.iceGatheringState === 'complete') resolve()
        })
      })
      return new Response(server.localDescription?.sdp ?? '', {
        status: 201,
        headers: {
          'Content-Type': 'application/sdp',
          Location: '/session/overflow-gesture-1',
        },
      })
    }

    const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms))
    try {
      const { mountAudioOnlyRemote, speakerStatus } = (await import(
        fixtureUrl
      )) as typeof import('./overflow-audio-fixture')
      speakerStatus.value = true
      const unmount = mountAudioOnlyRemote()
      const deadline = Date.now() + 10_000
      while (
        Date.now() < deadline &&
        (clients.length === 0 ||
          clients[0].connectionState !== 'connected' ||
          audioElements.length === 0)
      ) {
        await wait(50)
      }
      await wait(50)
      const firstElement = audioElements[0]
      document.body.click()
      await wait(50)
      const attemptsAfterUnlock = audioPlayAttempts
      const pausedAfterUnlock = firstElement?.paused

      firstElement.pause()
      await wait(50)
      const pausedBeforeResume = firstElement.paused
      document.body.click()
      await wait(50)
      const attemptsAfterResume = audioPlayAttempts
      const pausedAfterResume = firstElement.paused
      const sameElement = audioElements.every(el => el === firstElement)
      unmount()
      await wait(50)
      return {
        attemptsAfterUnlock,
        pausedAfterUnlock,
        pausedBeforeResume,
        attemptsAfterResume,
        pausedAfterResume,
        sameElement,
        signalingStateAfterUnmount: clients[0]?.signalingState,
      }
    } finally {
      window.fetch = nativeFetch
      window.RTCPeerConnection = NativePeer
      HTMLMediaElement.prototype.play = originalPlay
      for (const peer of servers) peer.close()
      for (const peer of clients) peer.close()
      for (const track of media.getTracks()) track.stop()
    }
  }, `/@fs${process.cwd()}/tests/webrtc/overflow-audio-fixture.ts`)

  expect(result).toEqual({
    attemptsAfterUnlock: 2,
    pausedAfterUnlock: false,
    pausedBeforeResume: true,
    attemptsAfterResume: 3,
    pausedAfterResume: false,
    sameElement: true,
    signalingStateAfterUnmount: 'closed',
  })
})
