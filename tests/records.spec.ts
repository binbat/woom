import { type APIRequestContext, expect, test } from '@playwright/test'
import {
  createMeeting,
  getApiToken,
  getUserId,
  joinMeetingFromWelcome,
  joinRoom,
} from './helper'

const CAPTION_TOKEN = 'e2e-caption-9f6c2a84d17b43e0a5c98f21e6d04b7a'

interface CaptionBody {
  id: string
  userId: string
  text: string
  isFinal: boolean
}

// Same transcription endpoint the caption bot uses; archiving is what matters
// here, so plain 201-asserting posts without SSE synchronization are fine
function postCaption(
  request: APIRequestContext,
  roomId: string,
  body: CaptionBody
) {
  return request.post(`/room/${roomId}/caption`, {
    headers: { Authorization: `Bearer ${CAPTION_TOKEN}` },
    data: body,
  })
}

// Room-scoped meeting history: only the room owner sees archived records on
// the pre-join page, with transcripts and server-dependent minutes.
test.describe('meeting records', () => {
  test('owner sees transcript in room history', async ({ page, request }) => {
    const roomId = await createMeeting(page)
    await joinRoom(page, 'Alice')
    const userId = await getUserId(page)

    // final segments are archived into the record; partials never persist
    for (const body of [
      { id: 'f1', text: '第一句', isFinal: true },
      { id: 'f2', text: 'second sentence', isFinal: true },
      { id: 'p1', text: '不应该出现', isFinal: false },
    ]) {
      const res = await postCaption(request, roomId, { userId, ...body })
      expect(res.status()).toBe(201)
    }

    const headers = { Authorization: `Bearer ${await getApiToken(page)}` }
    const ended = await request.post(`/room/${roomId}/end`, { headers })
    expect(ended.ok()).toBe(true)

    await page.goto(`/${roomId}/records`)
    await expect(page.getByTestId('records-section')).toBeVisible()
    await expect(page.getByTestId('record-item')).toHaveCount(1)

    await page.getByTestId('record-expand').click()
    const transcript = page.getByTestId('record-transcript')
    await expect(transcript).toContainText('第一句')
    await expect(transcript).toContainText('second sentence')
    await expect(transcript).not.toContainText('不应该出现')

    // a record without artifacts shows both actions with default labels and
    // no content blocks; happy-path generation is not covered here because it
    // needs a live LLM upstream (Rust tests cover it with a mock upstream)
    await expect(page.getByTestId('record-minutes')).toContainText(
      'Generate minutes'
    )
    await expect(page.getByTestId('record-minutes')).not.toContainText(
      'Regenerate'
    )
    await expect(page.getByTestId('record-cleanup')).toContainText(
      'Polish transcript'
    )
    await expect(page.getByTestId('record-cleanup')).not.toContainText(
      'Regenerate'
    )
    await expect(page.getByTestId('minutes-content')).toHaveCount(0)
    await expect(page.getByTestId('cleanup-content')).toHaveCount(0)

    // the e2e server has no minutes upstream configured, so both generation
    // endpoints 404 and each artifact shows its own independent hint
    await page.getByTestId('record-minutes').click()
    await expect(page.getByTestId('minutes-hint')).toBeVisible()
    await expect(page.getByTestId('minutes-hint')).toContainText('not enabled')
    await expect(page.getByTestId('cleanup-hint')).toHaveCount(0)

    await page.getByTestId('record-cleanup').click()
    await expect(page.getByTestId('cleanup-hint')).toBeVisible()
    await expect(page.getByTestId('cleanup-hint')).toContainText('not enabled')
    await expect(page.getByTestId('minutes-hint')).toBeVisible()
  })

  test('non-owner sees no history', async ({ browser, request }) => {
    const aliceContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bobContext = await browser.newContext()
    const bob = await bobContext.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')

      let recordsRequests = 0
      bob.on('request', req => {
        if (new URL(req.url()).pathname === `/room/${roomId}/records`)
          recordsRequests++
      })
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      const headers = { Authorization: `Bearer ${await getApiToken(alice)}` }
      const ended = await request.post(`/room/${roomId}/end`, { headers })
      expect(ended.ok()).toBe(true)

      // Bob revisits the room records with his own credentials: no fetch, no section
      await bob.goto(`/${roomId}/records`, { waitUntil: 'networkidle' })
      await expect(bob.getByTestId('records-section')).toHaveCount(0)
      expect(recordsRequests).toBe(0)
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  test('polls until temporary minutes audio deletion finishes after transcription completes', async ({
    page,
    request,
  }) => {
    const roomId = await createMeeting(page)
    await joinRoom(page, 'Alice')

    const headers = { Authorization: `Bearer ${await getApiToken(page)}` }
    const ended = await request.post(`/room/${roomId}/end`, { headers })
    expect(ended.ok()).toBe(true)

    let calls = 0
    await page.route(`**/room/${roomId}/records`, async route => {
      calls += 1
      const response = await route.fetch()
      const list = (await response.json()) as Record<string, unknown>[]
      if (list[0]) {
        const startedAt = list[0].startedAt
        const durationSecs = list[0].durationSecs
        list[0] =
          calls === 1
            ? {
                ...list[0],
                audioTranscriptionStatus: 'completed',
                audioTranscript: 'E2E transcribed meeting audio',
                recordings: [
                  {
                    streamId: 'temp-stream',
                    kind: 'audio',
                    minutes: true,
                    transcriptionOnly: true,
                    userId: 'u1',
                    name: 'Alice',
                    recordDir: 's/r1',
                    startedAt,
                    durationSecs,
                  },
                ],
                transcriptionAudioDeletedAt: undefined,
              }
            : {
                ...list[0],
                audioTranscriptionStatus: 'completed',
                audioTranscript: 'E2E transcribed meeting audio',
                recordings: [],
                transcriptionAudioDeletedAt: Math.floor(Date.now() / 1000),
              }
      }
      await route.fulfill({ response, json: list })
    })

    await page.goto(`/${roomId}/records`)
    await page.getByTestId('record-expand').click()
    await expect(page.getByTestId('record-audio-transcript')).toContainText(
      'E2E transcribed meeting audio'
    )
    await expect(
      page.getByTestId('record-transcription-audio-deleted')
    ).toBeVisible()
    await expect(page.getByTestId('record-recordings')).toHaveCount(0)
    await expect(page.getByTestId('record-audio-transcription')).toHaveCount(0)
    expect(calls).toBeGreaterThanOrEqual(2)
  })
})
