import { expect, test } from '@playwright/test'
import { createMeeting, joinMeetingFromWelcome, joinRoom } from './helper'

const LANDSCAPE_PHONE = { width: 812, height: 375 }

test('landscape phone overlays the meeting chrome over the video stage', async ({
  page,
}) => {
  await page.setViewportSize(LANDSCAPE_PHONE)
  await createMeeting(page)
  await joinRoom(page, 'Alice')

  const stage = await page.getByTestId('video-stage').boundingBox()
  const controls = await page.getByTestId('meeting-controls').boundingBox()
  const status = await page.getByTestId('layout-controls').boundingBox()
  if (!stage || !controls || !status) {
    throw new Error('Landscape meeting chrome is missing')
  }
  // the chrome no longer consumes stage height: the stage fills the shell
  expect(stage.y).toBeLessThanOrEqual(1)
  expect(stage.height).toBeGreaterThanOrEqual(LANDSCAPE_PHONE.height - 10)
  // both bars stay reachable as overlays within the viewport
  expect(status.y).toBeLessThanOrEqual(1)
  expect(controls.y + controls.height).toBeLessThanOrEqual(
    LANDSCAPE_PHONE.height
  )

  // rotating back to portrait restores the stacked layout
  await page.setViewportSize({ width: 375, height: 812 })
  const portraitStage = await page.getByTestId('video-stage').boundingBox()
  if (!portraitStage) throw new Error('Portrait video stage is missing')
  expect(portraitStage.y).toBeGreaterThan(10)
  expect(portraitStage.height).toBeLessThan(812 - 100)
})

test('tapping the stage hides and restores the meeting chrome', async ({
  page,
}) => {
  await page.setViewportSize(LANDSCAPE_PHONE)
  await createMeeting(page)
  await joinRoom(page, 'Alice')

  const stage = page.getByTestId('video-stage')
  const controls = page.getByTestId('meeting-controls')
  const status = page.getByTestId('layout-controls')
  await expect(controls).toBeVisible()
  await expect(status).toBeVisible()

  await stage.click({ position: { x: 8, y: 180 } })
  await expect(controls).toBeHidden()
  await expect(status).toBeHidden()

  await stage.click({ position: { x: 8, y: 180 } })
  await expect(controls).toBeVisible()
  await expect(status).toBeVisible()
})

test('double tapping a tile pins it as the speaker', async ({ page }) => {
  await page.setViewportSize(LANDSCAPE_PHONE)
  await createMeeting(page)
  await joinRoom(page, 'Alice')

  await expect(page.getByTestId('layout-select')).toHaveValue('auto')
  const tile = page.getByTestId('video-tile').first()
  await tile.dblclick()
  await expect(page.getByTestId('layout-select')).toHaveValue('speaker')
  await expect(tile.getByTestId('participant-pin')).toHaveAttribute(
    'aria-pressed',
    'true'
  )
  // the chrome toggle of the first tap is cancelled by the double tap
  await expect(page.getByTestId('meeting-controls')).toBeVisible()
})

test('swiping down the sheet handle dismisses the panel', async ({ page }) => {
  // bottom sheets are the portrait (and desktop-short-window) panel form
  await page.setViewportSize({ width: 375, height: 812 })
  await createMeeting(page)
  await joinRoom(page, 'Alice')

  const panel = page.getByTestId('members-panel')
  await page.getByTestId('members-toggle').click()
  await expect(panel).toBeVisible()

  const handle = page.getByTestId('sheet-drag-handle')
  const box = await handle.boundingBox()
  if (!box) throw new Error('Sheet drag handle is missing')
  const x = box.x + box.width / 2
  const y = box.y + box.height / 2
  await page.mouse.move(x, y)
  await page.mouse.down()
  await page.mouse.move(x, y + 140, { steps: 8 })
  await page.mouse.up()
  await expect(panel).toHaveCount(0)

  // a short drag snaps the sheet back instead of closing it
  await page.getByTestId('members-toggle').click()
  await expect(panel).toBeVisible()
  await page.mouse.move(x, y)
  await page.mouse.down()
  await page.mouse.move(x, y + 40, { steps: 4 })
  await page.mouse.up()
  await expect(panel).toBeVisible()

  // tapping the handle closes the sheet as well
  await handle.click()
  await expect(panel).toHaveCount(0)
})

test('landscape panels dock as a right-side drawer', async ({ page }) => {
  await page.setViewportSize(LANDSCAPE_PHONE)
  await createMeeting(page)
  await joinRoom(page, 'Alice')

  const panel = page.getByTestId('members-panel')
  await page.getByTestId('members-toggle').click()
  await expect(panel).toBeVisible()
  await expect(page.getByTestId('sheet-drag-handle')).toHaveCount(0)

  // wait out the slide-in animation: the drawer settles flush to the right
  await expect
    .poll(async () =>
      Math.round((await panel.boundingBox())?.x ?? Number.NaN)
    )
    .toBe(LANDSCAPE_PHONE.width - 320)

  // full-height drawer anchored to the right edge, under 2/3 of the width
  const box = await panel.boundingBox()
  if (!box) throw new Error('Members drawer is missing')
  expect(box.x + box.width).toBeLessThanOrEqual(LANDSCAPE_PHONE.width + 1)
  expect(box.height).toBeGreaterThanOrEqual(LANDSCAPE_PHONE.height - 1)
  expect(box.width).toBeLessThanOrEqual(LANDSCAPE_PHONE.width * 0.65)
  await expect(panel.getByTestId('member-row').first()).toBeVisible()

  // swipe right dismisses the drawer
  const x = box.x + box.width / 2
  const y = box.y + box.height / 2
  await page.mouse.move(x, y)
  await page.mouse.down()
  await page.mouse.move(x + 140, y, { steps: 8 })
  await page.mouse.up()
  await expect(panel).toHaveCount(0)

  // tapping the scrim closes the chat drawer as well
  await page.getByTestId('chat-toggle').click()
  const chatPanel = page.getByTestId('chat-panel')
  await expect(chatPanel).toBeVisible()
  await page.getByTestId('panel-scrim').click()
  await expect(chatPanel).toHaveCount(0)
})

test('swiping the speaker view cycles the focused participant', async ({
  browser,
}) => {
  const aliceContext = await browser.newContext({ viewport: LANDSCAPE_PHONE })
  const bobContext = await browser.newContext()
  try {
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    const room = await createMeeting(alice)
    await joinRoom(alice, 'Alice')
    await joinMeetingFromWelcome(bob, room)
    await joinRoom(bob, 'Bob')
    await expect(alice.getByTestId('video-tile')).toHaveCount(2)

    await alice.getByTestId('layout-select').selectOption('speaker')
    const speaker = alice.getByTestId('speaker-player')
    const initial = await speaker.getAttribute('data-stream-id')
    if (!initial) throw new Error('Speaker stream id is missing')

    const swipe = (fromRatio: number, toRatio: number) =>
      alice.getByTestId('main-stage').evaluate(
        (element, [from, to]) => {
          const rect = element.getBoundingClientRect()
          const y = rect.y + rect.height / 2
          const init = (x: number): PointerEventInit => ({
            pointerId: 1,
            pointerType: 'touch',
            clientX: x,
            clientY: y,
            bubbles: true,
          })
          element.dispatchEvent(
            new PointerEvent('pointerdown', init(rect.x + rect.width * from))
          )
          element.dispatchEvent(
            new PointerEvent('pointerup', init(rect.x + rect.width * to))
          )
        },
        [fromRatio, toRatio]
      )

    await swipe(0.7, 0.3)
    await expect(speaker).not.toHaveAttribute('data-stream-id', initial)
    await swipe(0.3, 0.7)
    await expect(speaker).toHaveAttribute('data-stream-id', initial)
  } finally {
    await aliceContext.close()
    await bobContext.close()
  }
})
