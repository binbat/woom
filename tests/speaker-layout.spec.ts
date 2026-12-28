import { type BrowserContext, expect, type Page, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  getStreamId,
  joinMeetingFromWelcome,
  joinRoom,
  mockDisplayMedia,
  openSettings,
} from './helper'

async function participantTile(page: Page, id: string) {
  const tiles = page.getByTestId('video-tile')
  const index = await tiles.evaluateAll(
    (nodes, streamId) =>
      nodes.findIndex(node => node.getAttribute('data-stream-id') === streamId),
    id
  )
  expect(index).toBeGreaterThanOrEqual(0)
  return tiles.nth(index)
}

for (const viewport of [
  { width: 1280, height: 800 },
  { width: 390, height: 844 },
  { width: 812, height: 375 },
  { width: 800, height: 600 },
  { width: 3840, height: 2160 },
]) {
  test(`switches layouts and pins without replacing media at ${viewport.width}px`, async ({
    browser,
  }, testInfo) => {
    const aliceContext = await browser.newContext({ viewport })
    const bobContext = await browser.newContext()
    try {
      const alice = await aliceContext.newPage()
      const bob = await bobContext.newPage()
      const room = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      if (viewport.width < 1024) {
        await alice.getByTestId('more-toggle').click()
        await expect(alice.getByTestId('mobile-toggle-speaker')).toContainText(
          'On'
        )
        await alice.getByTestId('more-close').click()
      }
      await joinMeetingFromWelcome(bob, room)
      await joinRoom(bob, 'Bob')
      const bobId = await getStreamId(bob)
      await expect(alice.getByTestId('video-tile')).toHaveCount(2)
      const remote = alice.getByTestId('video-grid').getByTestId('video-remote')
      await expectVideoPlaying(remote)
      const originalVideo = await remote.elementHandle()
      const originalTrack = await remote.evaluateHandle(
        (video: HTMLVideoElement) =>
          (video.srcObject as MediaStream).getVideoTracks()[0]
      )
      const requests: string[] = []
      alice.on('request', request => {
        if (
          request.method() === 'POST' &&
          /\/(whip|whep)\//.test(new URL(request.url()).pathname)
        )
          requests.push(request.url())
      })

      await alice.getByTestId('layout-select').selectOption('speaker')
      const main = alice.getByTestId('speaker-player')
      await expect(main).toHaveAttribute('data-stream-id', bobId)
      await expectVideoPlaying(main.getByTestId('video-remote'))
      expect(
        await main
          .getByTestId('video-remote')
          .evaluate(
            (video: HTMLVideoElement, track) =>
              (video.srcObject as MediaStream).getVideoTracks()[0] === track,
            originalTrack
          )
      ).toBe(true)
      await expect(main.getByTestId('video-remote')).toHaveJSProperty(
        'muted',
        true
      )

      const pin = (await participantTile(alice, bobId)).getByTestId(
        'participant-pin'
      )
      await pin.click()
      await expect(pin).toHaveAttribute('aria-pressed', 'true')
      await expect(alice.getByTestId('focus-participant')).toHaveValue(bobId)

      // The main picture and strip must fit, and must not overlap each other.
      const pictureBounds = await main.boundingBox()
      const stripBounds = await alice.getByTestId('video-grid').boundingBox()
      if (!pictureBounds || !stripBounds)
        throw new Error('Speaker layout is missing')
      expect(pictureBounds.width).toBeGreaterThan(200)
      expect(pictureBounds.height).toBeGreaterThan(120)
      expect(pictureBounds.y + pictureBounds.height).toBeLessThanOrEqual(
        viewport.height
      )
      expect(
        pictureBounds.x + pictureBounds.width <= stripBounds.x + 1 ||
          pictureBounds.y + pictureBounds.height <= stripBounds.y + 1
      ).toBe(true)
      await alice.screenshot({ path: testInfo.outputPath('speaker.png') })

      await alice.getByTestId('layout-select').selectOption('grid')
      await expect(main).toHaveCount(0)
      await expect(pin).toHaveAttribute('aria-pressed', 'false')
      await expectVideoPlaying(remote)
      await alice.getByTestId('layout-select').selectOption('auto')
      expect(
        await remote.evaluate(
          (video, original) => video === original,
          originalVideo
        )
      ).toBe(true)
      expect(requests).toEqual([])

      // Preferences survive reload, while a pin does not survive rejoining.
      await pin.click()
      await alice.reload()
      await joinRoom(alice, 'Alice')
      await expect(alice.getByTestId('layout-select')).toHaveValue('speaker')
      await expect(alice.getByTestId('focus-participant')).toHaveValue('')
      await expectVideoPlaying(main.getByTestId('video-remote'))
      await openSettings(alice)
      await expect(
        alice.getByTestId('settings-content').getByTestId('layout-select')
      ).toHaveValue('speaker')
      await alice
        .getByTestId('settings-content')
        .getByTestId('layout-select')
        .selectOption('grid')
      await alice.getByTestId('settings-close').click()
      await expect(alice.getByTestId('layout-select')).toHaveValue('grid')
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })
}

test('shared screens follow layout and pin choices, and leaving clears the pin', async ({
  browser,
}) => {
  const contexts: BrowserContext[] = []
  try {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    contexts.push(aliceContext, bobContext)
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    await mockDisplayMedia(bob)
    const room = await createMeeting(alice)
    await joinRoom(alice, 'Alice')
    await joinMeetingFromWelcome(bob, room)
    await joinRoom(bob, 'Bob')
    const aliceId = await getStreamId(alice)
    const bobId = await getStreamId(bob)
    await bob.getByTestId('toggle-screen').click()
    await expectVideoPlaying(
      alice.getByTestId('presentation-player').getByTestId('video-remote')
    )
    await alice.getByTestId('layout-select').selectOption('grid')
    await expect(alice.getByTestId('presentation-player')).toHaveCount(0)
    await expectVideoPlaying(
      (await participantTile(alice, `${bobId}-screen`)).getByTestId(
        'video-remote'
      )
    )
    await alice.getByTestId('layout-select').selectOption('speaker')
    await expectVideoPlaying(
      alice.getByTestId('presentation-player').getByTestId('video-remote')
    )
    const pin = (await participantTile(alice, aliceId)).getByTestId(
      'participant-pin'
    )
    await pin.click()
    await expect(alice.getByTestId('speaker-player')).toHaveAttribute(
      'data-stream-id',
      aliceId
    )
    await expectVideoPlaying(
      alice.getByTestId('speaker-player').getByTestId('video-self')
    )
    await expect(
      alice.getByTestId('speaker-player').getByTestId('video-self')
    ).toHaveCSS('transform', 'matrix(-1, 0, 0, 1, 0, 0)')
    await pin.click()
    await expectVideoPlaying(
      alice.getByTestId('presentation-player').getByTestId('video-remote')
    )
    await bob.getByTestId('toggle-screen').click()
    await alice.getByTestId('focus-participant').selectOption(bobId)
    await expect(alice.getByTestId('speaker-player')).toHaveAttribute(
      'data-stream-id',
      bobId
    )
    await bob.getByTestId('hang-up').click()
    await expect(alice.getByTestId('focus-participant')).toHaveValue('')
    await expect(alice.getByTestId('speaker-player')).toHaveAttribute(
      'data-stream-id',
      aliceId
    )
    await expectVideoPlaying(
      alice.getByTestId('speaker-player').getByTestId('video-self')
    )
  } finally {
    await Promise.all(contexts.map(context => context.close()))
  }
})

test('promotes a hidden participant and respects manual video choices', async ({
  browser,
}) => {
  test.setTimeout(180_000)
  const contexts: BrowserContext[] = []
  try {
    let room = ''
    const participants: { page: Page; id: string }[] = []
    for (let index = 0; index < 10; index++) {
      const context = await browser.newContext()
      contexts.push(context)
      const page = await context.newPage()
      if (index === 0) room = await createMeeting(page)
      else await joinMeetingFromWelcome(page, room)
      await joinRoom(page, `User ${index}`)
      participants.push({ page, id: await getStreamId(page) })
    }
    const host = participants[0].page
    await expect(host.getByTestId('members-count')).toHaveText('10')
    await expect(host.getByTestId('video-tile')).toHaveCount(9)
    const visibleIds = await host
      .getByTestId('video-tile')
      .evaluateAll(nodes =>
        nodes.map(node => node.getAttribute('data-stream-id'))
      )
    const hidden = participants.find(
      participant => !visibleIds.includes(participant.id)
    )
    if (!hidden) throw new Error('Hidden participant is missing')
    const initialAudioOnly = host.getByTestId('audio-only-remote')
    await expect(initialAudioOnly).toHaveCount(1)
    await expect(
      host.getByTestId('video-grid').getByTestId('audio-only-remote')
    ).toHaveCount(0)
    await expect(initialAudioOnly).toHaveAttribute('data-stream-id', hidden.id)
    await expect(initialAudioOnly).toHaveAttribute(
      'data-connection-state',
      'connected'
    )
    await host.getByTestId('layout-select').selectOption('speaker')
    await host.getByTestId('focus-participant').selectOption(hidden.id)
    const main = host.getByTestId('speaker-player')
    await expect(main).toHaveAttribute('data-stream-id', hidden.id)
    await expectVideoPlaying(main.getByTestId('video-remote'))
    await expect(host.getByTestId('video-tile')).toHaveCount(9)
    await expect(host.getByTestId('overflow-tile')).toContainText('+1')
    const swappedAudioOnly = host.getByTestId('audio-only-remote')
    await expect(swappedAudioOnly).toHaveCount(1)
    await expect(swappedAudioOnly).not.toHaveAttribute(
      'data-stream-id',
      hidden.id
    )
    await expect(swappedAudioOnly).toHaveAttribute(
      'data-connection-state',
      'connected'
    )
    const tile = await participantTile(host, hidden.id)
    await tile.getByTestId('remote-video-toggle').click()
    await expect(main.getByTestId('video-off-avatar')).toBeVisible()
    await host.getByTestId('focus-participant').selectOption(participants[0].id)
    await host.getByTestId('focus-participant').selectOption(hidden.id)
    await expect(main.getByTestId('video-off-avatar')).toBeVisible()
    await (await participantTile(host, hidden.id))
      .getByTestId('remote-video-toggle')
      .click()
    await expectVideoPlaying(main.getByTestId('video-remote'))
  } finally {
    await Promise.all(contexts.map(context => context.close()))
  }
})
