import { expect, type Page, test } from '@playwright/test'
import type { WHEPContext } from '../../webapp/components/use/whep'
import { expectVideoPlaying } from '../helper'

type Mode = 'playing' | 'muted' | 'no-media' | 'rejected' | 'failed'

declare global {
  interface Window {
    rtc: {
      context: WHEPContext
      clients: RTCPeerConnection[]
      servers: RTCPeerConnection[]
      media: MediaStream
      requests: number[]
      logs: { event: string; data?: Record<string, unknown> }[]
      nativeStats: () => Promise<RTCStatsReport>
      mode: Mode
      playback: {
        rebindingAttempts: number
        video?: HTMLVideoElement
      }
    }
  }
}

async function setup(page: Page, mode: Mode) {
  await page.route('**/__webrtc', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.goto('/__webrtc')
  await page.evaluate(async mode => {
    const moduleUrl = '/components/use/whep.ts'
    const { WHEPContext } = (await import(
      moduleUrl
    )) as typeof import('../../webapp/components/use/whep')
    const NativePeer = RTCPeerConnection
    const media = await navigator.mediaDevices.getUserMedia({
      audio: true,
      video: true,
    })
    const clients: RTCPeerConnection[] = []
    const servers: RTCPeerConnection[] = []
    window.RTCPeerConnection = class extends NativePeer {
      constructor(configuration?: RTCConfiguration) {
        super(configuration)
        clients.push(this)
      }
    }
    const context = new WHEPContext('test-stream')
    window.rtc = {
      context,
      clients,
      servers,
      media,
      mode,
      requests: [],
      logs: [],
      playback: { rebindingAttempts: 0 },
      nativeStats: () =>
        NativePeer.prototype.getStats.call(clients[clients.length - 1]),
    }
    // Browser-local SFU: use the real WHEP client and SDP negotiation, but
    // exchange media entirely within this Chromium process (no Docker ICE).
    const nativeFetch = window.fetch
    window.fetch = async (input, init) => {
      const url = String(input)
      if (url === '/log') {
        window.rtc.logs.push(...JSON.parse(String(init?.body)).logs)
        return new Response(null, { status: 204 })
      }
      if (!url.includes('/whep/test-stream') && !url.includes('/session/test'))
        return nativeFetch(input, init)
      if (init?.method !== 'POST') return new Response(null, { status: 204 })
      window.rtc.requests.push(Date.now())
      if (window.rtc.mode === 'failed')
        return new Response(null, { status: 503 })
      const server = new NativePeer()
      servers.push(server)
      const client = clients[clients.length - 1]
      client.addEventListener('icecandidate', event => {
        if (event.candidate)
          void server.addIceCandidate(event.candidate).catch(() => {})
      })
      await server.setRemoteDescription({
        type: 'offer',
        sdp: String(init?.body),
      })
      for (const transceiver of server.getTransceivers()) {
        const kind = transceiver.receiver.track.kind
        if (kind === 'video' && window.rtc.mode === 'rejected') {
          transceiver.direction = 'inactive'
        } else {
          transceiver.direction = 'sendonly'
          if (
            window.rtc.mode !== 'no-media' &&
            (kind === 'audio' || window.rtc.mode === 'playing')
          ) {
            await transceiver.sender.replaceTrack(
              media.getTracks().find(track => track.kind === kind) ?? null
            )
          }
        }
      }
      await server.setLocalDescription(await server.createAnswer())
      if (server.iceGatheringState !== 'complete') {
        await new Promise<void>(resolve => {
          server.addEventListener('icegatheringstatechange', () => {
            if (server.iceGatheringState === 'complete') resolve()
          })
        })
      }
      return new Response(server.localDescription?.sdp, {
        status: 201,
        headers: { Location: '/session/test' },
      })
    }
    context.setRemoteStatus({
      name: 'Publisher',
      state: 'connected' as import('../../webapp/lib/api').StreamState,
      audioAt: 1,
      videoAt: 1,
      screen: false,
      screenAt: 0,
    })
    await context.start()
    // Drive the same watchdog deterministically, without waiting real minutes.
    clearInterval(context.timer)
  }, mode)
  await expect
    .poll(() => page.evaluate(() => window.rtc.context.userStatus.state))
    .toBe(mode === 'failed' ? 'failed' : 'connected')
}

async function rtpPackets(page: Page, kind: 'audio' | 'video') {
  return page.evaluate(async kind => {
    let packets = 0
    const stats = await window.rtc.nativeStats()
    stats.forEach(stat => {
      if (stat.type === 'inbound-rtp' && stat.kind === kind)
        packets += stat.packetsReceived
    })
    return packets
  }, kind)
}

async function tickWithAudio(page: Page) {
  const before = await rtpPackets(page, 'audio')
  await expect.poll(() => rtpPackets(page, 'audio')).toBeGreaterThan(before)
  await page.evaluate(() => window.rtc.context.run())
}

async function decodedVideoFrames(page: Page) {
  return page.evaluate(async () => {
    let frames = 0
    const stats = await window.rtc.nativeStats()
    stats.forEach(stat => {
      if (stat.type === 'inbound-rtp' && stat.kind === 'video')
        frames += stat.framesDecoded ?? 0
    })
    return frames
  })
}

async function attachPlaybackElement(page: Page) {
  await page.evaluate(() => {
    const { context, playback } = window.rtc
    const video = document.createElement('video')
    video.autoplay = true
    video.muted = true
    video.playsInline = true
    video.dataset.testid = 'screen-playback'
    video.srcObject = new MediaStream(context.stream.getVideoTracks())
    const source = Object.getOwnPropertyDescriptor(
      HTMLMediaElement.prototype,
      'srcObject'
    )
    Object.defineProperty(video, 'srcObject', {
      get: () => source?.get?.call(video),
      set: (value: MediaProvider | null) => {
        if (value === null) playback.rebindingAttempts++
        source?.set?.call(video, value)
      },
    })
    document.body.append(video)
    playback.video = video
    context.setPlaybackElement(video)
  })
  await expectVideoPlaying(page.getByTestId('screen-playback'))
}

async function freezePlayback(
  page: Page,
  receiveCompleteFrames: boolean,
  persistAcrossReconnect = false
) {
  await page.evaluate(
    async ({ receiveCompleteFrames, persistAcrossReconnect }) => {
      const { clients, context, nativeStats, playback } = window.rtc
      const video = playback.video
      if (!video) throw new Error('Playback element is missing')
      context.setRemoteStatus({ ...context.remoteStatus, screenAt: 1 })
      Object.defineProperty(video, 'currentTime', {
        configurable: true,
        value: video.currentTime,
      })
      const quality = video.getVideoPlaybackQuality()
      Object.defineProperty(video, 'getVideoPlaybackQuality', {
        configurable: true,
        value: () => quality,
      })
      const frozen = await nativeStats()
      const client = persistAcrossReconnect
        ? (Object.getPrototypeOf(clients[0]) as RTCPeerConnection)
        : clients[0]
      client.getStats = async () => {
        const stats = await nativeStats()
        const samples = new Map()
        stats.forEach((stat, id) => {
          const baseline = frozen.get(id)
          samples.set(
            id,
            stat.type === 'inbound-rtp' && stat.kind === 'video'
              ? {
                  ...stat,
                  framesDecoded: baseline?.framesDecoded ?? 0,
                  framesReceived: receiveCompleteFrames
                    ? stat.framesReceived
                    : baseline?.framesReceived,
                }
              : stat
          )
        })
        return samples as RTCStatsReport
      }
    },
    { receiveCompleteFrames, persistAcrossReconnect }
  )
}

async function runPlaybackChecks(page: Page, start: number, ticks: number) {
  for (let tick = 1; tick <= ticks; tick++) {
    await page.clock.setFixedTime(start + tick * 5_000)
    await tickWithAudio(page)
  }
}

test('publisher prefers H264 and retains supported codecs in its actual SDP offer', async ({
  page,
}) => {
  await setup(page, 'playing')
  const result = await page.evaluate(async () => {
    const moduleUrl = '/lib/rtp.ts'
    const { preferPublishCodecs } = (await import(
      moduleUrl
    )) as typeof import('../../webapp/lib/rtp')
    const pc = new RTCPeerConnection()
    pc.addTransceiver('video', { direction: 'sendonly' })
    preferPublishCodecs(pc)
    const offer = await pc.createOffer()
    pc.close()
    const video = offer.sdp?.split('m=video')[1]
    if (!video) throw new Error('Video offer is missing')
    const payload = video.trim().split(/\s+/)[2]
    return {
      offered: [...video.matchAll(/a=rtpmap:\d+ (\w+)\//g)].map(match =>
        match[1].toLowerCase()
      ),
      supported: RTCRtpSender.getCapabilities('video')?.codecs.map(codec =>
        codec.mimeType.split('/')[1].toLowerCase()
      ),
      first: video.match(new RegExp(`a=rtpmap:${payload} (\\w+)`))?.[1],
      h264: RTCRtpSender.getCapabilities('video')?.codecs.some(
        codec => codec.mimeType.toLowerCase() === 'video/h264'
      ),
    }
  })
  expect(result.first).toBe(result.h264 ? 'H264' : 'VP9')
  expect(result.offered).toEqual(expect.arrayContaining(result.supported ?? []))
})

for (const mode of ['muted', 'rejected'] as const) {
  test(`${mode} video preserves the same live audio connection`, async ({
    page,
  }) => {
    await setup(page, mode)
    const audioTrack = await page.evaluate(
      () => window.rtc.context.stream.getAudioTracks()[0].id
    )
    const start = Date.now()
    await runPlaybackChecks(page, start, 3)
    expect(
      await page.evaluate(() => window.rtc.context.export().playbackIssue)
    ).toBe('video')
    // Repeated checks used to replace the complete WHEP connection every
    // other tick. Verify native RTP still arrives and the audio track survives.
    await runPlaybackChecks(page, start + 15_000, 8)
    expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)
    expect(
      await page.evaluate(() => ({
        id: window.rtc.context.stream.getAudioTracks()[0].id,
        state: window.rtc.context.stream.getAudioTracks()[0].readyState,
        connection: window.rtc.clients[0].connectionState,
      }))
    ).toEqual({ id: audioTrack, state: 'live', connection: 'connected' })
    const diagnostic = await page.evaluate(() => {
      window.dispatchEvent(new Event('beforeunload'))
      return window.rtc.logs.find(
        entry => entry.event === 'whep_video_unavailable'
      )
    })
    if (mode === 'rejected') {
      expect(diagnostic?.data).toMatchObject({
        diagnosis: 'video_transceiver_not_negotiated_for_receive',
        suggestedAction:
          'compare_video_transceiver_direction_and_codec_with_publisher_sdp',
        videoTransceivers: [
          expect.objectContaining({ currentDirection: 'inactive' }),
        ],
      })
    }
  })
}

for (const unavailable of ['empty', 'failed'] as const) {
  test(`${unavailable} stats preserve unmuted audio during a video failure`, async ({
    page,
  }) => {
    await setup(page, 'muted')
    await tickWithAudio(page)
    await page.evaluate(unavailable => {
      window.rtc.clients[0].getStats = async () => {
        if (unavailable === 'failed') throw new Error('Stats unavailable')
        return new Map() as RTCStatsReport
      }
    }, unavailable)
    await runPlaybackChecks(page, Date.now(), 5)
    expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)
    expect(
      await page.evaluate(() => window.rtc.context.export().playbackIssue)
    ).toBe('video')
    await tickWithAudio(page)
    const statsLogs = await page.evaluate(() => {
      window.dispatchEvent(new Event('beforeunload'))
      return window.rtc.logs.filter(
        entry => entry.event === 'whep_rtp_stats_failed'
      )
    })
    expect(statsLogs).toHaveLength(unavailable === 'failed' ? 1 : 0)
    if (unavailable === 'failed') {
      expect(statsLogs[0].data).toMatchObject({
        errorName: 'Error',
        diagnosis: 'browser_does_not_provide_peer_connection_stats',
        suggestedAction:
          'check_browser_webrtc_stats_support_and_use_track_state_as_fallback',
      })
    }
  })
}

test('a decoder stall is detected even when the video track is unmuted', async ({
  page,
}) => {
  await setup(page, 'playing')
  await expect.poll(() => decodedVideoFrames(page)).toBeGreaterThan(0)
  expect(
    await page.evaluate(
      () => window.rtc.context.stream.getVideoTracks()[0].muted
    )
  ).toBe(false)
  await page.evaluate(() => {
    const client = window.rtc.clients[0]
    const getStats = client.getStats.bind(client)
    client.getStats = async () => {
      const stats = await getStats()
      const frozen = new Map()
      stats.forEach((stat, id) => {
        frozen.set(
          id,
          stat.type === 'inbound-rtp' && stat.kind === 'video'
            ? { ...stat, framesDecoded: 0 }
            : stat
        )
      })
      return frozen as RTCStatsReport
    }
  })
  const start = Date.now()
  await runPlaybackChecks(page, start, 3)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBe('video')
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)
  // Once decoding resumes, clear the warning without replacing audio.
  await page.evaluate(() => {
    window.rtc.clients[0].getStats = window.rtc.nativeStats
  })
  await tickWithAudio(page)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBeUndefined()
  const logs = await page.evaluate(() => {
    window.dispatchEvent(new Event('beforeunload'))
    return window.rtc.logs
  })
  const diagnostic = logs.find(
    entry => entry.event === 'whep_video_unavailable'
  )
  expect(diagnostic?.data?.reason).toBe('video_not_decoding')
  expect(diagnostic?.data).toMatchObject({
    diagnosis: 'video_packets_received_but_not_decoded',
    suggestedAction: 'compare_negotiated_codec_with_browser_decoder_support',
  })
  expect(diagnostic?.data?.rtp).toEqual(
    expect.arrayContaining([
      expect.objectContaining({
        kind: 'audio',
        codec: 'audio/opus',
        packets: expect.any(Number),
      }),
      expect.objectContaining({ kind: 'video', frames: 0 }),
    ])
  )
  expect(JSON.stringify(logs)).not.toMatch(/a=ice-|a=candidate|v=0|Bearer /)
})

test('a static screen with incoming RTP keeps the current subscription', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  await freezePlayback(page, false)
  const packets = await rtpPackets(page, 'video')
  await tickWithAudio(page)
  await runPlaybackChecks(page, Date.now(), 9)
  expect(await rtpPackets(page, 'video')).toBeGreaterThan(packets)
  expect(
    await page.evaluate(() => ({
      issue: window.rtc.context.export().playbackIssue,
      rebinds: window.rtc.playback.rebindingAttempts,
      requests: window.rtc.requests.length,
    }))
  ).toEqual({ issue: undefined, rebinds: 0, requests: 1 })
})

test('a frozen camera with no new frames reports a stall unlike a static screen', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  await freezePlayback(page, false)
  await page.evaluate(() => {
    const { context } = window.rtc
    context.setRemoteStatus({ ...context.remoteStatus, screenAt: 0 })
  })
  await tickWithAudio(page)
  const start = Date.now()
  await runPlaybackChecks(page, start, 3)
  const result = await page.evaluate(() => {
    window.dispatchEvent(new Event('beforeunload'))
    return {
      issue: window.rtc.context.export().playbackIssue,
      rebinds: window.rtc.playback.rebindingAttempts,
      stall: window.rtc.logs.find(
        entry => entry.event === 'whep_video_unavailable'
      ),
    }
  })
  expect(result.issue).toBe('video')
  expect(result.rebinds).toBeGreaterThan(0)
  expect(result.stall?.data).toMatchObject({
    remote: { video: true, screen: false },
  })
})

test('a frozen screen rebinds video while the same audio connection keeps playing', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  await freezePlayback(page, true)
  const originalAudio = await page.evaluate(
    () => window.rtc.context.stream.getAudioTracks()[0].id
  )
  await tickWithAudio(page)
  const start = Date.now()
  await runPlaybackChecks(page, start, 3)
  const stalled = await page.evaluate(() => ({
    issue: window.rtc.context.export().playbackIssue,
    rebinds: window.rtc.playback.rebindingAttempts,
    requests: window.rtc.requests.length,
  }))
  expect(stalled.issue).toBe('video')
  expect(stalled.rebinds).toBeGreaterThan(0)
  expect(stalled.requests).toBe(1)

  // The delayed keyframe restores decoder progress before the video element
  // moves again. Keep the warning visible until the viewer can see playback.
  await page.evaluate(() => {
    window.rtc.clients[0].getStats = window.rtc.nativeStats
  })
  await runPlaybackChecks(page, start + 15_000, 1)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBe('video')

  await page.evaluate(() => {
    const { video } = window.rtc.playback
    if (!video) throw new Error('Playback element is missing')
    Reflect.deleteProperty(video, 'currentTime')
    Reflect.deleteProperty(video, 'getVideoPlaybackQuality')
  })
  await expectVideoPlaying(page.getByTestId('screen-playback'))
  await runPlaybackChecks(page, start + 20_000, 1)
  expect(
    await page.evaluate(() => ({
      issue: window.rtc.context.export().playbackIssue,
      audio: window.rtc.context.stream.getAudioTracks()[0].id,
      audioState: window.rtc.context.stream.getAudioTracks()[0].readyState,
      connection: window.rtc.clients[0].connectionState,
      requests: window.rtc.requests.length,
    }))
  ).toEqual({
    issue: undefined,
    audio: originalAudio,
    audioState: 'live',
    connection: 'connected',
    requests: 1,
  })
})

test('RTP without an initial complete frame reconnects to request a keyframe', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  await freezePlayback(page, false, true)
  await page.evaluate(() => {
    const { clients, context, nativeStats, playback } = window.rtc
    context.setRemoteStatus({ ...context.remoteStatus, screenAt: 0 })
    const session = Reflect.get(context, 'session') as { videoPlayed: boolean }
    session.videoPlayed = false
    Object.defineProperty(playback.video, 'videoWidth', {
      configurable: true,
      value: 0,
    })
    Object.defineProperty(playback.video, 'readyState', {
      configurable: true,
      value: HTMLMediaElement.HAVE_NOTHING,
    })
    clients[0].getStats = async () => {
      const stats = await nativeStats()
      const samples = new Map()
      stats.forEach((stat, id) => {
        samples.set(
          id,
          stat.type === 'inbound-rtp' && stat.kind === 'video'
            ? {
                ...stat,
                framesDecoded: 0,
                framesReceived: 0,
                keyFramesDecoded: 0,
              }
            : stat
        )
      })
      return samples as RTCStatsReport
    }
  })
  const start = Date.now()
  await runPlaybackChecks(page, start, 3)
  await expect
    .poll(() => page.evaluate(() => window.rtc.requests.length))
    .toBe(2)
  const result = await page.evaluate(() => {
    window.dispatchEvent(new Event('beforeunload'))
    return {
      rebinds: window.rtc.playback.rebindingAttempts,
      restart: window.rtc.logs.find(
        entry =>
          entry.event === 'whep_watchdog_restart' &&
          entry.data?.reason === 'video_not_decoding'
      ),
    }
  })
  expect(result.rebinds).toBe(0)
  expect(result.restart?.data).toMatchObject({
    diagnosis: 'video_rtp_without_complete_initial_frame',
    suggestedAction: 'restart_whep_to_request_a_fresh_keyframe',
  })
})

test('recovering a paused video restores advancing playback without replacing audio', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  const audio = await page.evaluate(() => {
    const { context, playback } = window.rtc
    playback.video?.pause()
    return context.stream.getAudioTracks()[0].id
  })
  const start = Date.now()
  await runPlaybackChecks(page, start, 3)
  await expectVideoPlaying(page.getByTestId('screen-playback'))
  await runPlaybackChecks(page, start + 15_000, 2)
  expect(
    await page.evaluate(() => ({
      issue: window.rtc.context.export().playbackIssue,
      rebinds: window.rtc.playback.rebindingAttempts,
      audio: window.rtc.context.stream.getAudioTracks()[0].id,
      requests: window.rtc.requests.length,
    }))
  ).toEqual({ issue: undefined, rebinds: 1, audio, requests: 1 })
})

test('a persistent screen stall triggers only one full reconnect with healthy audio', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  await freezePlayback(page, true, true)
  const start = Date.now()
  await runPlaybackChecks(page, start, 5)
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)

  for (let offset = 30_000; offset <= 45_000; offset += 5_000) {
    if ((await page.evaluate(() => window.rtc.requests.length)) === 2) break
    await runPlaybackChecks(page, start + offset - 5_000, 1)
    await page.evaluate(() => window.rtc.context.start())
  }
  await expect
    .poll(() => page.evaluate(() => window.rtc.requests.length))
    .toBe(2)
  await expect
    .poll(() => page.evaluate(() => window.rtc.context.userStatus.state))
    .toBe('connected')
  await runPlaybackChecks(page, start + 45_000, 12)
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(2)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBe('video')
})

test('a hidden screen does not report a playback stall or reconnect', async ({
  page,
}) => {
  await setup(page, 'playing')
  await attachPlaybackElement(page)
  await freezePlayback(page, true)
  await page.evaluate(() => {
    const { context, playback } = window.rtc
    playback.video?.remove()
    context.setPlaybackElement(null)
  })
  await runPlaybackChecks(page, Date.now(), 9)
  const state = await page.evaluate(() => {
    window.dispatchEvent(new Event('beforeunload'))
    const { context, logs, requests } = window.rtc
    return {
      issue: context.export().playbackIssue,
      requests: requests.length,
      stall: logs.find(entry => entry.event === 'whep_video_unavailable'),
    }
  })
  expect(state).toEqual({ issue: undefined, requests: 1, stall: undefined })
})

test('permanent signaling failures back off, stop, and allow manual retry', async ({
  page,
}) => {
  await setup(page, 'failed')
  const epoch = Date.now()
  // setFixedTime changes Date.now without fast-forwarding ICE or logger timers.
  for (const offset of [0, 1_000, 5_000, 9_999, 10_000, 29_999, 30_000]) {
    await page.clock.setFixedTime(epoch + offset)
    await page.evaluate(async () => {
      await window.rtc.context.run()
      await window.rtc.context.start()
    })
  }
  const requests = await page.evaluate(() => window.rtc.requests)
  expect(requests).toHaveLength(4)
  expect(requests.slice(1).map(time => time - epoch)).toEqual([
    0, 10_000, 30_000,
  ])
  for (const offset of [70_000, 120_000, 3_600_000]) {
    await page.clock.setFixedTime(epoch + offset)
    await page.evaluate(() => window.rtc.context.run())
  }
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(4)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBe('recovery')
  await page.evaluate(() => window.rtc.context.restart())
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(5)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBeUndefined()
  await page.evaluate(() => window.rtc.context.run())
  await page.evaluate(() => window.rtc.context.start())
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(6)
})

test('a WHEP connection stuck after signaling is replaced once and closes the old peer', async ({
  page,
}) => {
  await setup(page, 'playing')
  const signaledAt = await page.evaluate(() => {
    const { context, clients } = window.rtc
    const session = Reflect.get(context, 'session') as { signaledAt: number }
    Object.defineProperty(clients[0], 'connectionState', {
      configurable: true,
      value: 'connecting',
    })
    context.userStatus.state =
      'connecting' as import('../../webapp/lib/api').StreamState
    return session.signaledAt
  })
  await page.clock.setFixedTime(signaledAt + 14_999)
  await page.evaluate(() => window.rtc.context.run())
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)

  await page.clock.setFixedTime(signaledAt + 15_000)
  await page.evaluate(() => window.rtc.context.run())
  await expect
    .poll(() => page.evaluate(() => window.rtc.requests.length))
    .toBe(2)
  await expect
    .poll(() => page.evaluate(() => window.rtc.clients[0].signalingState))
    .toBe('closed')
  await expect
    .poll(() => page.evaluate(() => window.rtc.context.userStatus.state))
    .toBe('connected')
})

test('stopping during a pending stats sample cannot restart or update the client', async ({
  page,
}) => {
  await setup(page, 'playing')
  const result = await page.evaluate(async () => {
    const { context, clients } = window.rtc
    let resolveStats: (stats: RTCStatsReport) => void = () => {}
    clients[0].getStats = () =>
      new Promise(resolve => {
        resolveStats = resolve
      })
    const checking = context.run()
    await context.stop()
    resolveStats(new Map() as RTCStatsReport)
    await checking
    return {
      state: context.userStatus.state,
      tracks: context.stream.getTracks().length,
      issue: context.export().playbackIssue,
      requests: window.rtc.requests.length,
    }
  })
  expect(result).toEqual({
    state: 'closed',
    tracks: 0,
    issue: undefined,
    requests: 1,
  })
})

test('connected sessions with no decodable media share a bounded retry budget', async ({
  page,
}) => {
  await setup(page, 'no-media')
  const epoch = Date.now()
  for (const offset of [
    0, 5_000, 10_000, 15_000, 20_000, 25_000, 30_000, 35_000, 40_000, 45_000,
    50_000, 60_000, 3_600_000,
  ]) {
    await page.clock.setFixedTime(epoch + offset)
    await page.evaluate(async () => {
      await window.rtc.context.run()
      await window.rtc.context.start()
    })
    await expect
      .poll(() => page.evaluate(() => window.rtc.context.userStatus.state))
      .toBe('connected')
  }
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(4)
  expect(
    await page.evaluate(() => window.rtc.context.export().playbackIssue)
  ).toBe('recovery')

  // Merely reaching "connected" must not replenish retries. Sustained real
  // media progress does, so a later, unrelated transport failure can recover.
  await page.evaluate(async () => {
    const { media, servers } = window.rtc
    window.rtc.mode = 'playing'
    await Promise.all(
      servers
        .at(-1)
        ?.getTransceivers()
        .map(transceiver =>
          transceiver.sender.replaceTrack(
            media
              .getTracks()
              .find(track => track.kind === transceiver.receiver.track.kind) ??
              null
          )
        ) ?? []
    )
  })
  // The video watchdog starts its healthy window on decoded frames.
  await expect.poll(() => decodedVideoFrames(page)).toBeGreaterThan(0)
  await page.clock.setFixedTime(epoch + 3_601_000)
  await tickWithAudio(page)
  const frames = await decodedVideoFrames(page)
  await expect.poll(() => decodedVideoFrames(page)).toBeGreaterThan(frames)
  await page.clock.setFixedTime(epoch + 3_631_000)
  await tickWithAudio(page)
  await page.evaluate(async () => {
    const client = window.rtc.clients[window.rtc.clients.length - 1]
    client.close()
    client.dispatchEvent(new Event('connectionstatechange'))
    await window.rtc.context.run()
    await window.rtc.context.start()
  })
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(5)
})

test('the video warning offers a working manual reconnect', async ({
  page,
}) => {
  await setup(page, 'rejected')
  await page.evaluate(async fixtureUrl => {
    await window.rtc.context.stop()
    const { mountPlayer } = (await import(
      fixtureUrl
    )) as typeof import('./fixture')
    mountPlayer()
  }, `/@fs${process.cwd()}/tests/webrtc/fixture.ts`)
  await expect(page.getByTestId('remote-playback-issue')).toBeVisible({
    timeout: 25_000,
  })
  expect(await page.evaluate(() => window.rtc.requests.length)).toBe(2)
  await page.evaluate(() => {
    window.rtc.mode = 'playing'
  })
  await page.getByTestId('remote-playback-reconnect').click()
  await expect(page.getByTestId('remote-playback-issue')).toHaveCount(0)
  await expect
    .poll(() => page.evaluate(() => window.rtc.requests.length))
    .toBe(3)
  // Decode real frames after reconnect; presence alone cannot prove recovery.
  await expectVideoPlaying(page.getByTestId('video-remote'))
})
