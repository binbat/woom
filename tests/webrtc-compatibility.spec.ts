import { expect, type Page, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  joinMeetingFromWelcome,
  joinRoom,
} from './helper'

type OfferFailure =
  | 'none'
  | 'first-video'
  | 'all-video'
  | 'all'
  | 'first-video-answer'
type BrowserLog = {
  event: string
  msg?: string
  data?: Record<string, unknown>
}

interface OfferSummary {
  audio: boolean
  video: boolean
  codecs: string[]
}

declare global {
  interface Window {
    rejectedLocalOffers: number
    publishPeers: RTCPeerConnection[]
    subscribedPeers: RTCPeerConnection[]
  }
}

async function rejectLocalOffers(page: Page, failure: OfferFailure) {
  await page.addInitScript(failure => {
    const NativePeer = RTCPeerConnection
    window.rejectedLocalOffers = 0
    window.publishPeers = []
    window.RTCPeerConnection = class extends NativePeer {
      async setLocalDescription(description?: RTCLocalSessionDescriptionInit) {
        const publishing = this.getTransceivers().some(
          transceiver =>
            transceiver.direction === 'sendonly' || !!transceiver.sender.track
        )
        const videoOffer = /(^|\n)m=video /.test(description?.sdp ?? '')
        if (
          publishing &&
          description?.type === 'offer' &&
          (failure === 'all' ||
            (videoOffer &&
              (failure === 'all-video' ||
                (failure === 'first-video' &&
                  window.rejectedLocalOffers === 0))))
        ) {
          window.rejectedLocalOffers++
          throw new DOMException(
            'Video settings rejected\r\na=ice-pwd:synthetic-ice-password',
            'OperationError'
          )
        }
        await super.setLocalDescription(description)
        if (publishing && !window.publishPeers.includes(this)) {
          window.publishPeers.push(this)
        }
      }

      async setRemoteDescription(description: RTCSessionDescriptionInit) {
        const publishing = this.getTransceivers().some(
          transceiver =>
            transceiver.direction === 'sendonly' || !!transceiver.sender.track
        )
        const hasVideo = this.getTransceivers().some(
          transceiver => transceiver.receiver.track.kind === 'video'
        )
        if (
          failure === 'first-video-answer' &&
          publishing &&
          hasVideo &&
          description.type === 'answer' &&
          window.rejectedLocalOffers === 0
        ) {
          window.rejectedLocalOffers++
          throw new DOMException(
            'Server answer rejected\r\na=ice-pwd:synthetic-ice-password',
            'OperationError'
          )
        }
        await super.setRemoteDescription(description)
      }
    }
  }, failure)
}

function collectWhipOffers(page: Page) {
  const offers: OfferSummary[] = []
  page.on('request', request => {
    if (
      request.method() !== 'POST' ||
      !new URL(request.url()).pathname.startsWith('/whip/')
    )
      return
    const sdp = request.postData() ?? ''
    const video = sdp
      .split(/(?:^|\n)m=/)
      .find(section => section.startsWith('video '))
    offers.push({
      audio: /(^|\n)m=audio /.test(sdp),
      video: !!video,
      codecs: [...(video?.matchAll(/a=rtpmap:\d+ ([^/\r\n]+)/g) ?? [])].map(
        match => match[1].toLowerCase()
      ),
    })
  })
  return offers
}

async function expectPublishing(page: Page, kind: 'audio' | 'video') {
  await expect
    .poll(
      () =>
        page.evaluate(async kind => {
          const peer = window.publishPeers.at(-1)
          if (peer?.connectionState !== 'connected') return 0
          const stats = await peer.getStats()
          let packets = 0
          stats.forEach(stat => {
            if (stat.type === 'outbound-rtp' && stat.kind === kind)
              packets += stat.packetsSent
          })
          return packets
        }, kind),
      { timeout: 30_000 }
    )
    .toBeGreaterThan(0)
}

test('blocks joining from an invite when the browser has no WebRTC API', async ({
  page,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, 'RTCPeerConnection', { value: undefined })
  })
  const requests: string[] = []
  page.on('request', request => {
    const path = new URL(request.url()).pathname
    if (
      request.method() === 'POST' &&
      (path === '/user/' ||
        path.startsWith('/room/') ||
        path.startsWith('/whip/') ||
        path.startsWith('/whep/'))
    ) {
      requests.push(path)
    }
  })
  await page.goto('/123-456-789')
  await expect(page.getByTestId('unsupported-browser')).toBeVisible()
  await expect(page.getByTestId('meeting-id-input')).toHaveValue('123-456-789')
  await expect(page.getByTestId('join-meeting')).toBeDisabled()
  await expect(page.getByTestId('join-room')).toHaveCount(0)
  expect(requests).toEqual([])
})

test('publishes video with a conservative offer after the first local offer is rejected', async ({
  page,
}) => {
  const offers = collectWhipOffers(page)
  const diagnostics: BrowserLog[] = []
  const fallbackLogs: BrowserLog[] = []
  page.on('request', request => {
    if (
      request.method() !== 'POST' ||
      new URL(request.url()).pathname !== '/log'
    )
      return
    const logs = request.postDataJSON()?.logs as BrowserLog[] | undefined
    diagnostics.push(
      ...(logs ?? []).filter(log => log.event === 'whip_local_sdp_failed')
    )
    fallbackLogs.push(
      ...(logs ?? []).filter(log => log.event === 'whip_video_fallback')
    )
  })
  await rejectLocalOffers(page, 'first-video')
  await createMeeting(page)
  await expectVideoPlaying(page.getByTestId('video-self'))
  await joinRoom(page, 'Publisher')

  await expectPublishing(page, 'video')
  await expectPublishing(page, 'audio')
  expect(await page.evaluate(() => window.rejectedLocalOffers)).toBe(1)
  expect(offers).toHaveLength(2)
  expect(offers[0].codecs.length).toBeGreaterThan(1)
  expect(offers[1]).toEqual({ audio: true, video: true, codecs: ['h264'] })
  await expect.poll(() => diagnostics.length).toBe(1)
  expect(diagnostics[0].data).toMatchObject({
    mode: 'preferred',
    stage: 'setLocalDescription',
    errorName: 'OperationError',
    diagnosis: 'browser_rejected_local_sdp',
    suggestedAction:
      'check_browser_codec_capabilities_and_local_sdp_diagnostics',
    senderVideoCodecs: expect.arrayContaining([
      expect.objectContaining({ codec: 'h264' }),
    ]),
    receiverVideoCodecs: expect.arrayContaining([
      expect.objectContaining({ codec: 'h264' }),
    ]),
    offeredCodecs: expect.arrayContaining([
      expect.objectContaining({ codec: 'h264' }),
    ]),
  })
  await expect.poll(() => fallbackLogs.length).toBe(1)
  expect(fallbackLogs[0].data).toMatchObject({
    fromMode: 'preferred',
    toMode: 'baseline',
    diagnosis: 'browser_rejected_local_sdp',
  })
  expect(JSON.stringify(diagnostics)).not.toMatch(
    /a=ice-|synthetic-ice-password|v=0|Bearer /
  )
})

test('publishes audio without a video section after both video offers fail', async ({
  browser,
  page,
}) => {
  const offers = collectWhipOffers(page)
  const fallbackLogs: BrowserLog[] = []
  page.on('request', request => {
    if (
      request.method() !== 'POST' ||
      new URL(request.url()).pathname !== '/log'
    )
      return
    const logs = request.postDataJSON()?.logs as BrowserLog[] | undefined
    fallbackLogs.push(
      ...(logs ?? []).filter(log => log.event === 'whip_video_fallback')
    )
  })
  await rejectLocalOffers(page, 'all-video')
  const roomId = await createMeeting(page)
  await expectVideoPlaying(page.getByTestId('video-self'))
  await joinRoom(page, 'Publisher')

  await expect(page.getByTestId('video-negotiation-unavailable')).toBeVisible()
  await expectPublishing(page, 'audio')
  await expect.poll(() => fallbackLogs.length).toBe(2)
  expect(fallbackLogs[1].data).toMatchObject({
    fromMode: 'baseline',
    toMode: 'audio-only',
    diagnosis: 'browser_rejected_local_sdp',
    suggestedAction:
      'check_browser_codec_capabilities_and_local_sdp_diagnostics',
  })
  expect(await page.evaluate(() => window.rejectedLocalOffers)).toBe(2)
  expect(offers.map(offer => offer.video)).toEqual([true, true, false])
  expect(offers[2]).toEqual({ audio: true, video: false, codecs: [] })
  await expect(page.getByTestId('toggle-video')).toBeDisabled()

  const listenerContext = await browser.newContext()
  try {
    const listener = await listenerContext.newPage()
    await listener.addInitScript(() => {
      const NativePeer = RTCPeerConnection
      window.subscribedPeers = []
      window.RTCPeerConnection = class extends NativePeer {
        constructor(configuration?: RTCConfiguration) {
          super(configuration)
          this.addEventListener('track', event => {
            if (event.track.kind === 'audio') window.subscribedPeers.push(this)
          })
        }
      }
    })
    await joinMeetingFromWelcome(listener, roomId)
    await joinRoom(listener, 'Listener')
    await expect
      .poll(
        () =>
          listener.evaluate(async () => {
            const peer = window.subscribedPeers.at(-1)
            if (peer?.connectionState !== 'connected') return 0
            const stats = await peer.getStats()
            let packets = 0
            stats.forEach(stat => {
              if (stat.type === 'inbound-rtp' && stat.kind === 'audio')
                packets += stat.packetsReceived
            })
            return packets
          }),
        { timeout: 30_000 }
      )
      .toBeGreaterThan(0)
  } finally {
    await listenerContext.close()
  }
})

test('identifies a server answer rejected by the browser', async ({ page }) => {
  const publishFailures: BrowserLog[] = []
  page.on('request', request => {
    if (
      request.method() !== 'POST' ||
      new URL(request.url()).pathname !== '/log'
    )
      return
    const logs = request.postDataJSON()?.logs as BrowserLog[] | undefined
    publishFailures.push(
      ...(logs ?? []).filter(log => log.event === 'whip_publish_failed')
    )
  })
  await rejectLocalOffers(page, 'first-video-answer')
  await createMeeting(page)
  await expectVideoPlaying(page.getByTestId('video-self'))
  await joinRoom(page, 'Publisher')

  await expect.poll(() => publishFailures.length).toBe(1)
  expect(publishFailures[0].data).toMatchObject({
    mode: 'preferred',
    phase: 'setRemoteDescription',
    errorName: 'OperationError',
    diagnosis: 'browser_rejected_server_sdp_answer',
    suggestedAction:
      'compare_browser_codec_capabilities_with_live777_answer_and_server_logs',
  })
  expect(JSON.stringify(publishFailures)).not.toMatch(
    /a=ice-|synthetic-ice-password|v=0|Bearer /
  )
})

test('stops automatic publish retries when every local offer is rejected', async ({
  page,
}) => {
  await page.clock.install()
  const offers = collectWhipOffers(page)
  await rejectLocalOffers(page, 'all')
  await createMeeting(page)
  await expectVideoPlaying(page.getByTestId('video-self'))
  await joinRoom(page, 'Publisher')

  await expect(page.getByTestId('media-negotiation-failed')).toBeVisible()
  expect(offers.map(offer => offer.video)).toEqual([true, true, false])
  await page.clock.runFor(20_000)
  expect(await page.evaluate(() => window.rejectedLocalOffers)).toBe(3)
  expect(offers).toHaveLength(3)
})

test('joins with the camera off and adds video when the camera is enabled', async ({
  page,
}) => {
  const offers = collectWhipOffers(page)
  await rejectLocalOffers(page, 'none')
  await createMeeting(page)
  await expectVideoPlaying(page.getByTestId('video-self'))
  const camera = page.getByTestId('toggle-video')
  await camera.click()
  await expect(camera).toHaveAttribute('data-active', 'false')
  await joinRoom(page, 'Publisher')

  await expectPublishing(page, 'audio')
  expect(offers).toEqual([{ audio: true, video: false, codecs: [] }])
  await expect(page.getByTestId('video-negotiation-unavailable')).toHaveCount(0)

  await camera.click()
  await expect(camera).toHaveAttribute('data-active', 'true')
  await expectVideoPlaying(page.getByTestId('video-self'))
  await expectPublishing(page, 'video')
  await expectPublishing(page, 'audio')
  expect(offers.map(offer => offer.video)).toEqual([false, true])
})
