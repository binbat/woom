import { once } from 'node:events'
import {
  request as httpRequest,
  type IncomingMessage,
  type RequestOptions,
} from 'node:http'
import { request as httpsRequest } from 'node:https'
import { expect, type Page, test } from '@playwright/test'
import { expectVideoPlaying, joinRoom } from './helper'

const AGENT_TOKEN = 'e2e-agent-9f6c2a84d17b43e0a5c98f21e6d04b7a'

interface Publisher {
  token: string
  whipUrl: string
  heartbeatUrl: string
}

interface MeetingPublisher {
  meetingId: string
  publisher: Publisher
}

interface SseFrame {
  id: string
  kind: string
  data: {
    roomId: string
    meetingId: string
    startedAt: number
    durationSecs?: number
  }
}

class AgentSse {
  private request!: ReturnType<typeof httpRequest>
  private readonly ready: Promise<IncomingMessage>
  private response?: IncomingMessage
  private buffer = ''

  constructor(url: string) {
    const options: RequestOptions = {
      headers: { authorization: `Bearer ${AGENT_TOKEN}` },
    }
    const send = url.startsWith('https:') ? httpsRequest : httpRequest
    this.ready = new Promise((resolve, reject) => {
      this.request = send(url, options, response => {
        this.response = response
        response.setEncoding('utf8')
        response.on('data', (chunk: string) => {
          this.buffer += chunk
        })
        resolve(response)
      })
      this.request.once('error', reject)
      this.request.end()
    })
  }

  async opened(): Promise<void> {
    const response = await this.ready
    if (response.statusCode !== 200) {
      throw new Error(`Agent SSE returned status ${response.statusCode}`)
    }
  }

  async next(): Promise<SseFrame> {
    const response = await this.ready
    for (;;) {
      const end = this.buffer.indexOf('\n\n')
      if (end >= 0) {
        const block = this.buffer.slice(0, end + 2)
        this.buffer = this.buffer.slice(end + 2)
        const data = block
          .split('\n')
          .filter(line => line.startsWith('data:'))
          .map(line => line.slice(5).trim())
          .join('\n')
        if (!data) continue
        const id = block.match(/^id:\s*(.+)$/m)?.[1].trim() ?? ''
        const kind = block.match(/^event:\s*(.+)$/m)?.[1].trim() ?? ''
        return { id, kind, data: JSON.parse(data) }
      }
      await this.waitForData(response)
    }
  }

  close() {
    this.response?.destroy()
    this.request.destroy()
  }

  private async waitForData(response: IncomingMessage) {
    let timeout: ReturnType<typeof setTimeout> | undefined
    try {
      await Promise.race([
        once(response, 'data'),
        once(response, 'end').then(() => {
          throw new Error('Agent SSE ended unexpectedly')
        }),
        new Promise<never>((_, reject) => {
          timeout = setTimeout(
            () => reject(new Error('Timed out waiting for Agent SSE')),
            15_000
          )
        }),
      ])
    } finally {
      if (timeout) clearTimeout(timeout)
    }
  }
}

async function startPublisher(page: Page, meeting: MeetingPublisher) {
  await page.evaluate(async publisher => {
    type BrowserPublisher = {
      pc: RTCPeerConnection
      stream: MediaStream
      resource: string | null
      token: string
    }
    const browserWindow = window as Window & {
      __agentPublisher?: BrowserPublisher
    }
    const pc = new RTCPeerConnection()
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: true,
      video: true,
    })
    for (const track of stream.getTracks()) pc.addTrack(track, stream)
    await pc.setLocalDescription(await pc.createOffer())
    if (pc.iceGatheringState !== 'complete') {
      await new Promise<void>((resolve, reject) => {
        const timeout = setTimeout(
          () => reject(new Error('ICE gathering timed out')),
          10_000
        )
        pc.addEventListener('icegatheringstatechange', () => {
          if (pc.iceGatheringState === 'complete') {
            clearTimeout(timeout)
            resolve()
          }
        })
      })
    }
    const response = await fetch(publisher.whipUrl, {
      method: 'POST',
      headers: {
        authorization: `Bearer ${publisher.token}`,
        'content-type': 'application/sdp',
      },
      body: pc.localDescription?.sdp,
    })
    if (!response.ok) {
      throw new Error(`WHIP failed with status ${response.status}`)
    }
    await pc.setRemoteDescription({
      type: 'answer',
      sdp: await response.text(),
    })
    Object.assign(browserWindow, {
      __agentPublisher: {
        pc,
        stream,
        resource: response.headers.get('location'),
        token: publisher.token,
      } satisfies BrowserPublisher,
    })
  }, meeting.publisher)
}

async function stopPublisher(page: Page) {
  await page.evaluate(async () => {
    type BrowserPublisher = {
      pc: RTCPeerConnection
      stream: MediaStream
      resource: string | null
      token: string
    }
    const publisher = (
      window as Window & { __agentPublisher?: BrowserPublisher }
    ).__agentPublisher
    if (!publisher) return
    if (publisher.resource) {
      await fetch(publisher.resource, {
        method: 'DELETE',
        headers: { authorization: `Bearer ${publisher.token}` },
      }).catch(() => {})
    }
    for (const track of publisher.stream.getTracks()) track.stop()
    publisher.pc.close()
  })
}

test('Agent publishes over WHIP and emits room and global lifecycle SSE', async ({
  page,
  browser,
  request,
}) => {
  await page.goto('/')
  const origin = new URL(page.url()).origin
  const created = await request.post('/api/rooms', {
    headers: { authorization: `Bearer ${AGENT_TOKEN}` },
    data: { topic: 'Agent E2E' },
  })
  expect(created.status()).toBe(201)
  const { roomId } = (await created.json()) as { roomId: string }
  const roomEvents = new AgentSse(`${origin}/api/rooms/${roomId}/events`)
  const globalEvents = new AgentSse(`${origin}/api/meetings/events`)
  let viewer: Awaited<ReturnType<typeof browser.newPage>> | undefined
  try {
    await Promise.all([roomEvents.opened(), globalEvents.opened()])
    const started = await request.post(`/api/rooms/${roomId}/meetings`, {
      headers: { authorization: `Bearer ${AGENT_TOKEN}` },
      data: { name: 'Agent publisher', audio: true, video: true },
    })
    expect(started.status()).toBe(201)
    const meeting = (await started.json()) as MeetingPublisher
    const [roomStart, globalStart] = await Promise.all([
      roomEvents.next(),
      globalEvents.next(),
    ])
    for (const frame of [roomStart, globalStart]) {
      expect(frame.kind).toBe('meeting.started')
      expect(frame.data.roomId).toBe(roomId)
      expect(frame.data.meetingId).toBe(meeting.meetingId)
      expect(frame.data.durationSecs).toBeUndefined()
    }

    await startPublisher(page, meeting)
    await expect
      .poll(() =>
        page.evaluate(() => {
          type BrowserPublisher = { pc: RTCPeerConnection }
          return (window as Window & { __agentPublisher?: BrowserPublisher })
            .__agentPublisher?.pc.connectionState
        })
      )
      .toBe('connected')
    const heartbeat = await request.post(meeting.publisher.heartbeatUrl, {
      headers: { authorization: `Bearer ${meeting.publisher.token}` },
    })
    expect(heartbeat.status()).toBe(204)
    viewer = await browser.newPage()
    await viewer.goto(`${origin}/${roomId}`)
    await joinRoom(viewer, 'Viewer')
    await expectVideoPlaying(viewer.getByTestId('video-remote'))

    const ended = await request.post(`/api/meetings/${meeting.meetingId}/end`, {
      headers: { authorization: `Bearer ${AGENT_TOKEN}` },
    })
    expect(ended.status()).toBe(204)
    const [roomEnd, globalEnd] = await Promise.all([
      roomEvents.next(),
      globalEvents.next(),
    ])
    for (const frame of [roomEnd, globalEnd]) {
      expect(frame.kind).toBe('meeting.ended')
      expect(frame.data.roomId).toBe(roomId)
      expect(frame.data.meetingId).toBe(meeting.meetingId)
      expect(frame.data.startedAt).toEqual(expect.any(Number))
      expect(frame.data.durationSecs).toEqual(expect.any(Number))
      expect(frame.data).not.toHaveProperty('endedAt')
      expect(frame.data).not.toHaveProperty('reason')
    }
  } finally {
    roomEvents.close()
    globalEvents.close()
    await viewer?.close()
    await stopPublisher(page)
  }
})
