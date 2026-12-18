import { expect, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  joinMeetingFromWelcome,
  joinRoom,
  mockDisplayMedia,
} from './helper'

test.describe('single user meeting', () => {
  test('create, join with media, hang up', async ({ page }) => {
    const roomId = await createMeeting(page)

    // prepare lobby: name input and local preview with fake media
    await expect(page.getByTestId('name-input')).toBeVisible()
    await expectVideoPlaying(page.getByTestId('video-self'))

    await joinRoom(page, 'Alice')

    // in-call: meeting id shown, self video publishing
    await expect(page.getByTestId('meeting-id')).toHaveText(roomId)
    await expectVideoPlaying(page.getByTestId('video-self'))

    // hang up returns to the prepare lobby
    await page.getByTestId('hang-up').click()
    await expect(page.getByTestId('join-room')).toBeVisible()
  })

  test('mirrors local camera previews but not screen sharing', async ({
    page,
  }) => {
    await mockDisplayMedia(page)
    await createMeeting(page)

    const selfVideo = page.getByTestId('video-self')
    const mirrored = 'matrix(-1, 0, 0, 1, 0, 0)'
    await expectVideoPlaying(selfVideo)
    await expect(selfVideo).toHaveCSS('transform', mirrored)

    await joinRoom(page, 'Alice')
    await expect(selfVideo).toHaveCSS('transform', mirrored)

    const toggle = page.getByTestId('toggle-screen')
    await toggle.click()
    await expect(toggle).toHaveAttribute('data-active', 'true')
    await expect(selfVideo).toHaveCSS('transform', 'none')
    const presentation = page
      .getByTestId('presentation-player')
      .getByTestId('video-remote')
    await expectVideoPlaying(presentation)
    await expect(presentation).toHaveCSS('transform', 'none')

    await toggle.click()
    await expect(toggle).toHaveAttribute('data-active', 'false')
    await expect(selfVideo).toHaveCSS('transform', mirrored)
  })

  test('join existing meeting by id', async ({ page }) => {
    const roomId = await createMeeting(page)

    // re-join the same room from a fresh page load via URL
    await joinMeetingFromWelcome(page, roomId)

    await joinRoom(page, 'Bob')
    await expect(page.getByTestId('meeting-id')).toHaveText(roomId)
    await expectVideoPlaying(page.getByTestId('video-self'))
  })
})
