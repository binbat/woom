import { type ChildProcess, spawn } from 'node:child_process'
import { once } from 'node:events'
import { createServer, type Server } from 'node:http'
import { expect, type Locator, type Page, test } from '@playwright/test'
import {
  adminSignIn,
  createMeeting,
  expectVideoPlaying,
  getStreamId,
  joinRoom,
  openSettings,
} from './helper'

async function getLive777(page: Page, url: string) {
  const token = process.env.E2E_LIVE777_TOKEN
  return page.request.get(url, {
    headers: token ? { authorization: `Bearer ${token}` } : {},
  })
}

// The DASH segmenter targets 10s segments; crossing one boundary guarantees
// at least one complete segment in the finalized manifest.
const SEGMENT_WAIT_MS = 12_000

// Poll live777 directly (dev deployment has open auth) until the recording's
// manifest exists in storage — finalization is asynchronous after the stop.
async function waitForManifest(page: Page, streamId: string): Promise<string> {
  let mpdPath = ''
  await expect
    .poll(
      async () => {
        const res = await getLive777(
          page,
          `${process.env.E2E_LIVE777_URL || 'http://localhost:7777'}/api/playback/${streamId}`
        )
        if (!res.ok()) return 0
        const entries = (await res.json()) as { mpd_path: string }[]
        mpdPath = entries[0]?.mpd_path ?? ''
        return entries.length
      },
      { timeout: 30_000 }
    )
    .toBeGreaterThan(0)
  return mpdPath
}

async function openRecordingControls(page: Page) {
  await openSettings(page)
  await page.getByTestId('settings-tab-meeting').click()
  await expect(page.getByTestId('recording-controls')).toBeVisible()
}

function playbackFailures(page: Page) {
  const failures: string[] = []
  page.on('response', response => {
    const request = response.request()
    if (request.method() !== 'GET' || response.status() < 400) return
    const url = new URL(response.url())
    if (url.pathname.includes('/playback/')) {
      failures.push(`${response.status()} ${url.pathname}`)
    }
  })
  return failures
}

async function expectMediaPlaying(media: Locator, kind: 'audio' | 'video') {
  await expect(media).toBeVisible()
  await expect
    .poll(
      () => media.evaluate((element: HTMLMediaElement) => element.duration),
      {
        timeout: 30_000,
      }
    )
    .toBeGreaterThan(0)
  await media.evaluate((element: HTMLMediaElement) => {
    void element.play().catch(() => {})
  })
  if (kind === 'video') {
    await expectVideoPlaying(media)
    return
  }
  const startedAt = await media.evaluate(
    (element: HTMLMediaElement) => element.currentTime
  )
  await expect
    .poll(() =>
      media.evaluate((element: HTMLMediaElement) => element.currentTime)
    )
    .toBeGreaterThan(startedAt)
}

test('owner records a meeting and plays the recording back', async ({
  page,
}) => {
  const failedMediaRequests = playbackFailures(page)
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Recorder')
  const streamId = await getStreamId(page)
  await openRecordingControls(page)

  // owner-only toggle; REC indicator visible while recording
  await page.getByTestId('toggle-record').click()
  await expect(page.getByTestId('recording-indicator')).toBeVisible()
  await page.waitForTimeout(SEGMENT_WAIT_MS)
  await page.getByTestId('toggle-record').click()
  await expect(page.getByTestId('recording-indicator')).toBeHidden()
  await page.getByTestId('settings-close').click()

  // leaving (last participant) archives the meeting with its recordings
  await page.getByTestId('hang-up').click()
  await page.getByTestId('leave-meeting').click()
  const mpdPath = await waitForManifest(page, streamId)

  await page.goto(`/${roomId}/records`)
  await expect(page.getByTestId('record-item')).toHaveCount(1)
  await page.getByTestId('record-expand').click()
  const recordings = page.getByTestId('record-recordings')
  await expect(recordings).toBeVisible()
  await expect(recordings).toContainText('Recorder')

  await page.getByTestId('record-play').click()
  await expectMediaPlaying(page.getByTestId('dash-video'), 'video')
  await expect(page.getByTestId('dash-player-error')).toHaveCount(0)

  await adminSignIn(page)
  const adminItem = page
    .getByTestId('admin-record-item')
    .filter({ hasText: roomId })
  await adminItem.getByTestId('admin-record-expand').click()
  await adminItem.getByTestId('admin-tab-recordings').click()
  await adminItem.getByTestId('admin-recording-play').click()
  await expectMediaPlaying(adminItem.getByTestId('dash-video'), 'video')
  await expect(adminItem.getByTestId('dash-player-error')).toHaveCount(0)
  expect(failedMediaRequests).toEqual([])

  // Admin deletion removes the recording everywhere: the WOOM store entry,
  // the live777 index row, and the media files in storage.
  await adminItem.getByTestId('admin-recording-delete').click()
  await adminItem.getByTestId('admin-recording-delete').click()
  await expect(adminItem.getByTestId('admin-recording-item')).toHaveCount(0)

  await expect
    .poll(async () => {
      const res = await getLive777(
        page,
        `${process.env.E2E_LIVE777_URL || 'http://localhost:7777'}/api/playback/${streamId}`
      )
      return res.ok() ? ((await res.json()) as unknown[]).length : -1
    })
    .toBe(0)
  // The object is no longer served (live777 answers 500 for missing objects
  // rather than 404).
  const object = await getLive777(
    page,
    `${process.env.E2E_LIVE777_URL || 'http://localhost:7777'}/api/record/object/${mpdPath}`
  )
  expect(object.ok()).toBe(false)
})

test('owner records audio without a video track and plays it back', async ({
  page,
}) => {
  const failedMediaRequests = playbackFailures(page)
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Audio recorder')
  const streamId = await getStreamId(page)
  await openRecordingControls(page)

  await page.getByTestId('toggle-audio-record').click()
  await expect(page.getByTestId('audio-recording-indicator')).toBeVisible()
  await expect(page.getByTestId('recording-indicator')).toBeHidden()
  await page.waitForTimeout(SEGMENT_WAIT_MS)
  await page.getByTestId('toggle-audio-record').click()
  await expect(page.getByTestId('audio-recording-indicator')).toBeHidden()
  await page.getByTestId('settings-close').click()
  await page.getByTestId('hang-up').click()
  await page.getByTestId('leave-meeting').click()
  const mpdPath = await waitForManifest(page, streamId)

  const manifest = await getLive777(
    page,
    `${process.env.E2E_LIVE777_URL || 'http://localhost:7777'}/api/record/object/${mpdPath}`
  )
  expect(manifest.ok()).toBe(true)
  const manifestText = await manifest.text()
  expect(manifestText).toContain('contentType="audio"')
  expect(manifestText).not.toContain('contentType="video"')

  await page.goto(`/${roomId}/records`)
  await page.getByTestId('record-expand').click()
  await expect(page.getByTestId('record-recording-kind')).toHaveText('Audio')
  await page.getByTestId('record-play').click()
  await expect(page.getByTestId('dash-video')).toHaveCount(0)
  await expectMediaPlaying(page.getByTestId('dash-audio'), 'audio')
  await expect(page.getByTestId('dash-player-error')).toHaveCount(0)

  await adminSignIn(page)
  const adminItem = page
    .getByTestId('admin-record-item')
    .filter({ hasText: roomId })
  await adminItem.getByTestId('admin-record-expand').click()
  await adminItem.getByTestId('admin-tab-recordings').click()
  await adminItem.getByTestId('admin-recording-play').click()
  await expect(adminItem.getByTestId('dash-video')).toHaveCount(0)
  await expectMediaPlaying(adminItem.getByTestId('dash-audio'), 'audio')
  await expect(adminItem.getByTestId('dash-player-error')).toHaveCount(0)
  expect(failedMediaRequests).toEqual([])
})

const MINUTES_PORT = 4100
const MINUTES_ORIGIN = `http://127.0.0.1:${MINUTES_PORT}`

test.describe('AI minutes audio', () => {
  test.use({ baseURL: MINUTES_ORIGIN })

  let aiServer: Server
  let processes: ChildProcess[] = []
  let transcriptionRequests = 0

  test.beforeAll(async () => {
    aiServer = createServer((request, response) => {
      if (request.method !== 'POST' || request.url !== '/v1/chat/completions') {
        response.writeHead(404).end()
        return
      }
      let body = ''
      request.on('data', chunk => {
        body += chunk
      })
      request.on('end', () => {
        const payload = JSON.parse(body)
        const audio = payload.messages?.[0]?.content?.[0]?.input_audio?.data
        let content = 'E2E minutes from saved transcript'
        if (audio) {
          const encoded = String(audio).replace('data:audio/ogg;base64,', '')
          if (
            Buffer.from(encoded, 'base64').subarray(0, 4).toString() !== 'OggS'
          ) {
            response.writeHead(400).end()
            return
          }
          transcriptionRequests += 1
          content = 'E2E transcribed meeting audio'
        }
        response.writeHead(200, { 'content-type': 'application/json' })
        response.end(
          JSON.stringify({
            choices: [{ message: { role: 'assistant', content } }],
          })
        )
      })
    })
    aiServer.listen(0, '127.0.0.1')
    await once(aiServer, 'listening')
    const address = aiServer.address()
    if (!address || typeof address === 'string') {
      throw new Error('AI test server has no TCP port')
    }
    const aiUrl = `http://127.0.0.1:${address.port}/v1`
    const databaseUrl =
      process.env.E2E_DATABASE_URL ||
      'postgresql://woom:woom@localhost:5432/woom'
    const gatewayToken = 'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a'
    const gatewayUrl = 'http://127.0.0.1:6105'
    const sharedEnv = {
      ...process.env,
      WOOM__DATABASE__URL: databaseUrl,
      WOOM__LIVEMAN__URL:
        process.env.E2E_LIVE777_URL || 'http://localhost:7777',
      WOOM__AI__URL: gatewayUrl,
      WOOM__AI__TOKEN: gatewayToken,
      WOOM__AUTH__SECRET: 'e2e-9f6c2a84d17b43e0a5c98f21e6d04b7a',
    }
    processes = [
      spawn('./target/release/woom-ai', {
        env: {
          ...sharedEnv,
          WOOM__AI__LISTEN: '127.0.0.1:6105',
          WOOM__AI__QWEN_API_KEY: 'e2e-test-key',
          WOOM__AI__QWEN_URL: aiUrl,
          WOOM__AI__ASR_MODEL: 'e2e-transcription',
          WOOM__AI__MINUTES_URL: aiUrl,
          WOOM__AI__MINUTES_MODEL: 'e2e-minutes',
        },
        stdio: ['ignore', 'inherit', 'inherit'],
      }),
      spawn('./target/release/woom-api', {
        env: {
          ...sharedEnv,
          WOOM__API__LISTEN: `0.0.0.0:${MINUTES_PORT}`,
        },
        stdio: ['ignore', 'inherit', 'inherit'],
      }),
      spawn('./target/release/woom-worker', {
        env: { ...sharedEnv, WOOM__WORKER__LISTEN: '0.0.0.0:4102' },
        stdio: ['ignore', 'inherit', 'inherit'],
      }),
    ]
    await expect
      .poll(
        async () => {
          try {
            return (await fetch(MINUTES_ORIGIN)).ok
          } catch {
            return false
          }
        },
        { timeout: 30_000 }
      )
      .toBe(true)
  })

  test.afterAll(async () => {
    await Promise.all(
      processes.map(async child => {
        if (child.exitCode === null && child.signalCode === null) {
          const exited = once(child, 'exit')
          child.kill()
          await exited
        }
      })
    )
    if (aiServer?.listening) {
      aiServer.closeAllConnections()
      await new Promise<void>(resolve => aiServer.close(() => resolve()))
    }
  })

  test('deletes temporary audio after transcription and keeps minutes available', async ({
    page,
  }) => {
    const roomId = await createMeeting(page)
    await joinRoom(page, 'Minutes recorder')
    const streamId = await getStreamId(page)
    await openRecordingControls(page)

    await page.getByTestId('toggle-minutes-record').click()
    await expect(page.getByTestId('minutes-recording-indicator')).toBeVisible()
    await expect(page.getByTestId('audio-recording-indicator')).toBeHidden()
    await expect(page.getByTestId('recording-indicator')).toBeHidden()
    await page.waitForTimeout(SEGMENT_WAIT_MS)
    const live777 = process.env.E2E_LIVE777_URL || 'http://localhost:7777'
    const playback = await getLive777(
      page,
      `${live777}/api/playback/${streamId}`
    )
    expect(playback.ok()).toBe(true)
    const entries = (await playback.json()) as { mpd_path: string }[]
    expect(entries.length).toBeGreaterThan(0)
    const mpdPath = entries[0].mpd_path

    await page.getByTestId('settings-close').click()
    await page.getByTestId('hang-up').click()
    await page.getByTestId('leave-meeting').click()
    await page.goto(`/${roomId}/records`)
    await page.getByTestId('record-expand').click()
    await expect(page.getByTestId('record-audio-transcript')).toContainText(
      'E2E transcribed meeting audio',
      { timeout: 30_000 }
    )
    await expect(
      page.getByTestId('record-transcription-audio-deleted')
    ).toBeVisible()
    await expect(page.getByTestId('record-recordings')).toHaveCount(0)
    await expect(page.getByTestId('record-audio-transcription')).toHaveCount(0)
    expect(transcriptionRequests).toBeGreaterThan(0)

    await expect
      .poll(
        async () => {
          const res = await getLive777(
            page,
            `${live777}/api/playback/${streamId}`
          )
          return res.ok() ? ((await res.json()) as unknown[]).length : -1
        },
        { timeout: 30_000 }
      )
      .toBe(0)
    const deleted = await getLive777(
      page,
      `${live777}/api/record/object/${mpdPath}`
    )
    expect(deleted.ok()).toBe(false)

    await page.getByTestId('record-minutes').click()
    await expect(page.getByTestId('minutes-content')).toHaveText(
      'E2E minutes from saved transcript',
      { timeout: 30_000 }
    )
  })
})
