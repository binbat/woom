import { expect, test } from '@playwright/test'
import { enableOpusVbrAndDtx } from '../../webapp/lib/rtp'

test('enables Opus VBR and DTX without changing other SDP payloads', () => {
  const sdp = [
    'v=0',
    'm=audio 9 UDP/TLS/RTP/SAVPF 111 112 110',
    'a=rtpmap:111 opus/48000/2',
    'a=fmtp:111 minptime=10;useinbandfec=1;usedtx=0;cbr=1',
    'a=rtpmap:112 opus/48000/2',
    'a=rtpmap:110 telephone-event/8000',
    'a=fmtp:110 0-16',
    'm=video 9 UDP/TLS/RTP/SAVPF 111',
    'a=rtpmap:111 H264/90000',
    'a=fmtp:111 packetization-mode=1',
    '',
  ].join('\r\n')

  const transformed = enableOpusVbrAndDtx(sdp)
  expect(transformed).toContain(
    'a=fmtp:111 minptime=10;useinbandfec=1;cbr=0;usedtx=1\r\n'
  )
  expect(transformed).toContain(
    'a=rtpmap:112 opus/48000/2\r\na=fmtp:112 cbr=0;usedtx=1\r\n'
  )
  expect(transformed).toContain('a=fmtp:110 0-16\r\n')
  expect(transformed).toContain('a=fmtp:111 packetization-mode=1\r\n')
  expect(enableOpusVbrAndDtx(transformed)).toBe(transformed)
})

test('WHIP publisher negotiates Opus VBR and DTX with the browser', async ({
  page,
}) => {
  await page.route('**/__opus', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.route('**/log', route => route.fulfill({ status: 204 }))
  await page.goto('/__opus')
  const result = await page.evaluate(async () => {
    const moduleUrl = '/components/use/whip.ts'
    const { WHIPContext } = (await import(
      moduleUrl
    )) as typeof import('../../webapp/components/use/whip')
    const NativePeer = RTCPeerConnection
    const nativeFetch = window.fetch
    const media = await navigator.mediaDevices.getUserMedia({ audio: true })
    const publishers: RTCPeerConnection[] = []
    let server: RTCPeerConnection | undefined
    let postedOffer = ''
    window.RTCPeerConnection = class extends NativePeer {
      constructor(configuration?: RTCConfiguration) {
        super(configuration)
        publishers.push(this)
      }
    }
    window.fetch = async (input, init) => {
      const url = String(input)
      const path = new URL(url, location.origin).pathname
      if (path === '/log') return new Response(null, { status: 204 })
      if (path === '/whip/opus-test' && init?.method === 'POST') {
        postedOffer = String(init.body)
        server = new NativePeer()
        await server.setRemoteDescription({
          type: 'offer',
          sdp: postedOffer,
        })
        await server.setLocalDescription(await server.createAnswer())
        return new Response(server.localDescription?.sdp, {
          status: 201,
          headers: { Location: '/session/opus-test' },
        })
      }
      if (path.startsWith('/session/'))
        return new Response(null, { status: 204 })
      return nativeFetch(input, init)
    }
    const context = new WHIPContext('opus-test')
    context.stream = media
    const opusParameters = (sdp = '') => {
      const payload = sdp.match(/^a=rtpmap:(\d{1,3}) opus\/48000\/2\r?$/im)?.[1]
      const fmtp = payload
        ? sdp.match(new RegExp(`^a=fmtp:${payload} ([^\\r\\n]*)`, 'im'))?.[1]
        : undefined
      return { payload, parameters: fmtp?.split(';') ?? [] }
    }
    try {
      await context.start()
      const publisher = publishers.at(-1)
      if (!publisher) throw new Error('Publisher peer connection is missing')
      return {
        posted: opusParameters(postedOffer),
        local: opusParameters(publisher.localDescription?.sdp),
      }
    } finally {
      await context.stop()
      server?.close()
      publishers.forEach(peer => {
        peer.close()
      })
      media.getTracks().forEach(track => {
        track.stop()
      })
      window.fetch = nativeFetch
      window.RTCPeerConnection = NativePeer
    }
  })

  for (const description of [result.posted, result.local]) {
    expect(description.payload).toBeDefined()
    expect(description.parameters).toEqual(
      expect.arrayContaining(['cbr=0', 'usedtx=1'])
    )
    expect(
      description.parameters.filter(parameter => parameter === 'cbr=0')
    ).toHaveLength(1)
    expect(
      description.parameters.filter(parameter => parameter === 'usedtx=1')
    ).toHaveLength(1)
  }
})
