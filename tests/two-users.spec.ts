import { expect, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  joinMeetingFromWelcome,
  joinRoom,
} from './helper'

// Full-stack WebRTC scenario: Alice publishes (WHIP), Bob subscribes (WHEP)
// through Live777, and vice versa. Remote stream list is polled every 3s,
// so remote videos take a few seconds to appear.
test.describe('two users in one room', () => {
  test('both see each other video', async ({ browser }) => {
    const contextAlice = await browser.newContext()
    const contextBob = await browser.newContext()
    const alice = await contextAlice.newPage()
    const bob = await contextBob.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')

      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      // each side renders exactly one remote player, and it plays
      const bobRemote = bob.getByTestId('video-remote')
      await expect(bobRemote).toHaveCount(1, { timeout: 30_000 })
      await expectVideoPlaying(bobRemote)
      await expect(bob.getByTestId('video-self')).toHaveCSS(
        'transform',
        'matrix(-1, 0, 0, 1, 0, 0)'
      )
      await expect(bobRemote).toHaveCSS('transform', 'none')

      const aliceRemote = alice.getByTestId('video-remote')
      await expect(aliceRemote).toHaveCount(1, { timeout: 30_000 })
      await expectVideoPlaying(aliceRemote)
      await expect(alice.getByTestId('video-self')).toHaveCSS(
        'transform',
        'matrix(-1, 0, 0, 1, 0, 0)'
      )
      await expect(aliceRemote).toHaveCSS('transform', 'none')

      // Bob hangs up: his remote player disappears from Alice's view
      await bob.getByTestId('hang-up').click()
      await expect(alice.getByTestId('video-remote')).toHaveCount(0, {
        timeout: 30_000,
      })
    } finally {
      await contextAlice.close()
      await contextBob.close()
    }
  })

  test('owner leaves and the meeting continues; ending works for everyone', async ({
    browser,
  }) => {
    const contextAlice = await browser.newContext()
    const contextBob = await browser.newContext()
    const alice = await contextAlice.newPage()
    const bob = await contextBob.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')
      await expect(bob.getByTestId('video-remote')).toHaveCount(1, {
        timeout: 30_000,
      })

      // The owner leaves through the hang-up choice: Bob keeps meeting.
      // Cancelling the choice first keeps everyone in the meeting.
      await alice.getByTestId('hang-up').click()
      await expect(alice.getByTestId('hangup-choice')).toBeVisible()
      await alice.getByTestId('cancel-hangup').click()
      await expect(alice.getByTestId('hangup-choice')).toBeHidden()
      await expect(bob.getByTestId('hang-up')).toBeVisible()
      await alice.getByTestId('hang-up').click()
      await alice.getByTestId('leave-meeting').click()
      await expect(alice.getByTestId('join-room')).toBeVisible()
      await expect(bob.getByTestId('hang-up')).toBeVisible()
      await expect(bob.getByTestId('video-remote')).toHaveCount(0, {
        timeout: 30_000,
      })

      // Ending from the same dialog removes everyone.
      await joinRoom(alice, 'Alice')
      await expect(bob.getByTestId('video-remote')).toHaveCount(1, {
        timeout: 30_000,
      })
      await alice.getByTestId('hang-up').click()
      await alice.getByTestId('end-meeting-for-all').click()
      await expect(alice.getByTestId('join-room')).toBeVisible()
      await expect(bob.getByTestId('join-room')).toBeVisible({
        timeout: 30_000,
      })
    } finally {
      await contextAlice.close()
      await contextBob.close()
    }
  })
})
