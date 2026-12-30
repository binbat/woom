import { expect, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  getStreamId,
  getUserId,
  joinMeetingFromWelcome,
  joinRoom,
  mockDisplayMedia,
} from './helper'

test('same browser opens two tabs with distinct streams and shares screen to self', async ({
  browser,
}) => {
  const context = await browser.newContext()
  const tab1 = await context.newPage()
  const tab2 = await context.newPage()
  try {
    await mockDisplayMedia(tab2)
    const roomId = await createMeeting(tab1)
    await joinRoom(tab1, 'Alice')
    const userId1 = await getUserId(tab1)
    const streamId1 = await getStreamId(tab1)

    await joinMeetingFromWelcome(tab2, roomId)
    await joinRoom(tab2, 'Alice Screen')
    const userId2 = await getUserId(tab2)
    const streamId2 = await getStreamId(tab2)

    expect(userId2).toBe(userId1)
    expect(streamId2).not.toBe(streamId1)

    await expect(tab1.getByTestId('video-tile')).toHaveCount(2)
    await expect(tab2.getByTestId('video-tile')).toHaveCount(2)
    await expectVideoPlaying(tab1.getByTestId('video-remote'))
    await expectVideoPlaying(tab2.getByTestId('video-remote'))

    await tab2.getByTestId('toggle-screen').click()
    await expect(tab2.getByTestId('toggle-screen')).toHaveAttribute(
      'data-active',
      'true'
    )
    await expectVideoPlaying(
      tab1.getByTestId('presentation-player').getByTestId('video-remote')
    )

    // Leaving tab 2 must not disconnect tab 1.
    await tab2.getByTestId('hang-up').click()
    await tab2.getByTestId('leave-meeting').click()
    await expect(tab1.getByTestId('hang-up')).toBeVisible()
    await expect(tab1.getByTestId('video-tile')).toHaveCount(1)
    await expectVideoPlaying(tab1.getByTestId('video-self'))
  } finally {
    await context.close()
  }
})
