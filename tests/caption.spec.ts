import { type APIRequestContext, expect, test } from '@playwright/test'
import { createMeeting, getStreamId, joinRoom } from './helper'

const CAPTION_TOKEN = 'e2e-caption-9f6c2a84d17b43e0a5c98f21e6d04b7a'

interface CaptionBody {
  id: string
  userId: string
  text: string
  isFinal: boolean
  startedAtMs?: number
  translations?: Record<string, string>
}

// Server-side transcription endpoint; same shape the caption bot uses
function postCaption(
  request: APIRequestContext,
  roomId: string,
  body: CaptionBody,
  token = CAPTION_TOKEN
) {
  return request.post(`/room/${roomId}/caption`, {
    headers: { Authorization: `Bearer ${token}` },
    data: body,
  })
}

// Live captions: segments arrive over SSE and render as an overlay on the
// video stage; partial results share an id and revise in place.
test.describe('live captions', () => {
  test('shows each participant their selected translation language', async ({
    browser,
    request,
  }) => {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      const aliceUserId = await getStreamId(alice)
      await alice.getByTestId('settings-toggle').click()
      await expect(
        alice.getByTestId('caption-auto-translate-toggle')
      ).not.toBeChecked()
      await alice.getByTestId('caption-auto-translate-toggle').check()
      await alice.getByTestId('caption-language-select').selectOption('en')
      await alice.getByTestId('settings-close').click()

      await bob.goto(`/${roomId}`)
      await bob.getByTestId('join-meeting').click()
      await joinRoom(bob, 'Bob')
      await bob.getByTestId('settings-toggle').click()
      await bob.getByTestId('caption-auto-translate-toggle').check()
      await bob.getByTestId('caption-language-select').selectOption('zh-CN')
      await bob.getByTestId('settings-close').click()

      await expect(async () => {
        const res = await postCaption(request, roomId, {
          id: 'translated',
          userId: aliceUserId,
          text: '你好，世界',
          isFinal: true,
          translations: { en: 'Hello, world', 'zh-CN': '你好，世界' },
        })
        expect(res.status()).toBe(201)
        await expect(alice.getByTestId('caption-line')).toContainText(
          '你好，世界',
          { timeout: 1_000 }
        )
        await expect(alice.getByTestId('caption-translation-en')).toContainText(
          'Hello, world',
          { timeout: 1_000 }
        )
        await expect(
          bob.getByTestId('caption-translation-zh-CN')
        ).toContainText('你好，世界', { timeout: 1_000 })
      }).toPass({ timeout: 15_000 })

      await expect(alice.getByTestId('caption-translation-en')).toContainText(
        'Hello, world'
      )
      await expect(alice.getByTestId('caption-translation-zh-CN')).toHaveCount(
        0
      )
      await expect(bob.getByTestId('caption-translation-zh-CN')).toContainText(
        '你好，世界'
      )
      await expect(bob.getByTestId('caption-translation-en')).toHaveCount(0)

      await expect
        .poll(() =>
          bob.evaluate(
            () =>
              JSON.parse(localStorage.getItem('setting-storage') || '{}')
                .captionLanguage
          )
        )
        .toBe('zh-CN')
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  test('late translation gets reading time only for the selected language', async ({
    page,
    request,
  }) => {
    const roomId = await createMeeting(page)
    await joinRoom(page, 'Alice')
    const userId = await getStreamId(page)
    await page.getByTestId('settings-toggle').click()
    await page.getByTestId('caption-auto-translate-toggle').check()
    await page.getByTestId('caption-language-select').selectOption('en')
    await page.getByTestId('settings-close').click()
    const caption = {
      id: 'late-translation',
      userId,
      text: 'source',
      isFinal: true,
    }
    // The event channel can still be connecting after joining. Confirm
    // delivery before measuring expiry; reposting the same ID is idempotent.
    await expect(async () => {
      expect((await postCaption(request, roomId, caption)).status()).toBe(201)
      await expect(page.getByTestId('caption-overlay')).toBeVisible({
        timeout: 1_000,
      })
    }).toPass({ timeout: 15_000 })
    await expect(page.getByTestId('caption-overlay')).toBeHidden({
      timeout: 12_000,
    })
    expect(
      (
        await postCaption(request, roomId, {
          ...caption,
          translations: { 'zh-CN': '其他语言' },
        })
      ).status()
    ).toBe(201)
    await expect(page.getByTestId('caption-overlay')).toBeHidden()
    expect(
      (
        await postCaption(request, roomId, {
          ...caption,
          translations: { en: 'late English translation' },
        })
      ).status()
    ).toBe(201)
    await expect(page.getByTestId('caption-translation-en')).toContainText(
      'late English translation'
    )
    await expect(page.getByTestId('caption-overlay')).toBeHidden({
      timeout: 12_000,
    })
  })

  test('late finals display in speech order without earlier partials', async ({
    page,
    request,
  }) => {
    const roomId = await createMeeting(page)
    await joinRoom(page, 'Alice')
    const userId = await getStreamId(page)
    const start = Date.now() - 2000
    // Wait for actual delivery over either SSE or the cable before sending
    // the earlier sentence, so this always exercises reverse arrival order.
    await expect(async () => {
      expect(
        (
          await postCaption(request, roomId, {
            id: 'second',
            userId,
            text: 'second sentence',
            startedAtMs: start + 1000,
            isFinal: true,
          })
        ).status()
      ).toBe(201)
      await expect(page.getByTestId('caption-line')).toHaveText(
        ['Alice: second sentence'],
        { timeout: 1_000 }
      )
    }).toPass({ timeout: 15_000 })
    expect(
      (
        await postCaption(request, roomId, {
          id: 'first',
          userId,
          text: 'first sentence',
          startedAtMs: start,
          isFinal: true,
        })
      ).status()
    ).toBe(201)
    await expect(page.getByTestId('caption-line')).toHaveText([
      'Alice: first sentence',
      'Alice: second sentence',
    ])
  })

  test('renders, revises in place, and finalizes captions', async ({
    browser,
    request,
  }) => {
    const context = await browser.newContext()
    const alice = await context.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      const userId = await getStreamId(alice)

      await expect(alice.getByTestId('caption-overlay')).toHaveCount(0)

      // The SSE subscription may still be connecting right after join;
      // re-posting the same segment id is idempotent, so retry until the
      // overlay shows it.
      await expect(async () => {
        const res = await postCaption(request, roomId, {
          id: 's1',
          userId,
          text: '你',
          isFinal: false,
        })
        expect(res.status()).toBe(201)
        await expect(alice.getByTestId('caption-line')).toHaveCount(1, {
          timeout: 1_000,
        })
      }).toPass({ timeout: 15_000 })
      await expect(alice.getByTestId('caption-line')).toContainText('你')

      // a partial result with the same id revises the line in place
      let res = await postCaption(request, roomId, {
        id: 's1',
        userId,
        text: '你好，世',
        isFinal: false,
      })
      expect(res.status()).toBe(201)
      await expect(alice.getByTestId('caption-line')).toHaveCount(1)
      await expect(alice.getByTestId('caption-line')).toContainText('你好，世')

      // finalizing commits the full sentence
      res = await postCaption(request, roomId, {
        id: 's1',
        userId,
        text: '你好，世界',
        isFinal: true,
      })
      expect(res.status()).toBe(201)
      await expect(alice.getByTestId('caption-line')).toHaveCount(1)
      await expect(alice.getByTestId('caption-line')).toContainText(
        '你好，世界'
      )

      // A second-pass recognizer can revise that committed line using the
      // same id; it must not create a duplicate caption.
      res = await postCaption(request, roomId, {
        id: 's1',
        userId,
        text: '你好，世界！',
        isFinal: true,
      })
      expect(res.status()).toBe(201)
      await expect(alice.getByTestId('caption-line')).toHaveCount(1)
      await expect(alice.getByTestId('caption-line')).toContainText(
        '你好，世界！'
      )

      // a new segment id adds a second line
      res = await postCaption(request, roomId, {
        id: 's2',
        userId,
        text: '第二句',
        isFinal: true,
      })
      expect(res.status()).toBe(201)
      await expect(alice.getByTestId('caption-line')).toHaveCount(2)
      await expect(alice.getByTestId('caption-line').nth(1)).toContainText(
        '第二句'
      )
    } finally {
      await context.close()
    }
  })

  test('rejects invalid caption posts', async ({ browser, request }) => {
    const context = await browser.newContext()
    const alice = await context.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      const userId = await getStreamId(alice)

      // wrong bearer token
      let res = await postCaption(
        request,
        roomId,
        { id: 's1', userId, text: 'hello', isFinal: true },
        'e2e-caption-00000000000000000000000000000000'
      )
      expect(res.status()).toBe(401)

      // userId is not an active participant of the room
      res = await postCaption(request, roomId, {
        id: 's1',
        userId: '00000000-0000-0000-0000-000000000000',
        text: 'hello',
        isFinal: true,
      })
      expect(res.status()).toBe(403)

      // empty text
      res = await postCaption(request, roomId, {
        id: 's1',
        userId,
        text: '',
        isFinal: true,
      })
      expect(res.status()).toBe(400)
    } finally {
      await context.close()
    }
  })
})
