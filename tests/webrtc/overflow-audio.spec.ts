import { expect, test } from '@playwright/test'

test('overflow remote mounts an audio-only unmuted WHEP subscription and cleans up on unmount', async ({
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
    const audioElements: HTMLAudioElement[] = []
    let whepPosts = 0
    const originalPlay = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = function () {
      if (this instanceof HTMLAudioElement) audioElements.push(this)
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
      const { mountAudioOnlyRemote } = (await import(
        fixtureUrl
      )) as typeof import('./overflow-audio-fixture')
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
      const client = clients[0]
      const transceiverKinds = client
        .getTransceivers()
        .map(t => ({ kind: t.receiver.track.kind, direction: t.direction }))
      const stateBeforeUnmount = client.connectionState
      const audioMuted = audioElements.at(-1)?.muted
      const hasTestId =
        document.querySelector('[data-testid="audio-only-remote"]') !== null
      unmount()
      await new Promise(resolve => setTimeout(resolve, 50))
      return {
        whepPosts,
        transceiverKinds,
        stateBeforeUnmount,
        audioMuted,
        hasTestId,
        signalingStateAfterUnmount: client.signalingState,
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
    whepPosts: 1,
    transceiverKinds: [{ kind: 'audio', direction: 'recvonly' }],
    stateBeforeUnmount: 'connected',
    audioMuted: false,
    hasTestId: true,
    signalingStateAfterUnmount: 'closed',
  })
})
