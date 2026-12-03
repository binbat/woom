import { expect, type Page, test } from '@playwright/test'
import type { WHEPContext } from '../../webapp/components/use/whep'

type Mode = 'playing' | 'muted' | 'rejected' | 'failed'

declare global {
  interface Window {
    rtc: {
      context: WHEPContext
      clients: RTCPeerConnection[]
      servers: RTCPeerConnection[]
      requests: number[]
      logs: { event: string; data?: Record<string, unknown> }[]
      nativeStats: () => Promise<RTCStatsReport>
      mode: Mode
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
      mode,
      requests: [],
      logs: [],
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
          if (kind !== 'video' || window.rtc.mode === 'playing') {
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
      audio: true,
      video: true,
      screen: false,
    })
    await context.start()
    // Drive the same watchdog deterministically, without waiting real minutes.
    clearInterval(context.timer)
  }, mode)
  await expect
    .poll(() => page.evaluate(() => window.rtc.context.userStatus.state))
    .toBe(mode === 'failed' ? 'failed' : 'connected')
}

async function audioPackets(page: Page) {
  return page.evaluate(async () => {
    let packets = 0
    const stats = await window.rtc.nativeStats()
    stats.forEach(stat => {
      if (stat.type === 'inbound-rtp' && stat.kind === 'audio')
        packets += stat.packetsReceived
    })
    return packets
  })
}

async function tickWithAudio(page: Page) {
  const before = await audioPackets(page)
  await expect.poll(() => audioPackets(page)).toBeGreaterThan(before)
  await page.evaluate(() => window.rtc.context.run())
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
    await tickWithAudio(page)
    await tickWithAudio(page)
    expect(
      await page.evaluate(() => window.rtc.context.export().playbackIssue)
    ).toBe('video')
    // Repeated checks used to replace the complete WHEP connection every
    // other tick. Verify native RTP still arrives and the audio track survives.
    for (let i = 0; i < 8; i++) await tickWithAudio(page)
    expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)
    expect(
      await page.evaluate(() => ({
        id: window.rtc.context.stream.getAudioTracks()[0].id,
        state: window.rtc.context.stream.getAudioTracks()[0].readyState,
        connection: window.rtc.clients[0].connectionState,
      }))
    ).toEqual({ id: audioTrack, state: 'live', connection: 'connected' })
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
    for (let i = 0; i < 5; i++) {
      await page.evaluate(() => window.rtc.context.run())
    }
    expect(await page.evaluate(() => window.rtc.requests.length)).toBe(1)
    expect(
      await page.evaluate(() => window.rtc.context.export().playbackIssue)
    ).toBe('video')
    await tickWithAudio(page)
  })
}

test('a decoder stall is detected even when the video track is unmuted', async ({
  page,
}) => {
  await setup(page, 'playing')
  await expect
    .poll(() =>
      page.evaluate(async () => {
        let frames = 0
        const stats = await window.rtc.nativeStats()
        stats.forEach(stat => {
          if (stat.type === 'inbound-rtp' && stat.kind === 'video')
            frames += stat.framesDecoded ?? 0
        })
        return frames
      })
    )
    .toBeGreaterThan(0)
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
  await tickWithAudio(page)
  await tickWithAudio(page)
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
  await setup(page, 'playing')
  await page.evaluate(() => {
    RTCPeerConnection.prototype.getStats = async () =>
      new Map([
        ['audio', { type: 'inbound-rtp', kind: 'audio', packetsReceived: 0 }],
        ['video', { type: 'inbound-rtp', kind: 'video', framesDecoded: 0 }],
      ]) as unknown as RTCStatsReport
  })
  const epoch = Date.now()
  for (const offset of [
    0, 5_000, 6_000, 10_000, 15_000, 16_000, 35_000, 36_000, 75_000, 3_600_000,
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
  await page.evaluate(() => {
    delete (RTCPeerConnection.prototype as Partial<RTCPeerConnection>).getStats
  })
  await page.clock.setFixedTime(epoch + 3_601_000)
  await tickWithAudio(page)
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
    timeout: 20_000,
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
  const { expectVideoPlaying } = await import('../helper')
  await expectVideoPlaying(page.getByTestId('video-remote'))
})
