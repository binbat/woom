import { expect, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  joinMeetingFromWelcome,
  joinRoom,
} from './helper'

// Joining before device init completes must not lose the publish: start()
// waits for the first track instead of returning silently.
test.describe('slow device join (start race)', () => {
  test('publishes even when getUserMedia is slow', async ({ browser }) => {
    const contextAlice = await browser.newContext()
    const contextBob = await browser.newContext()
    const alice = await contextAlice.newPage()
    const bob = await contextBob.newPage()

    try {
      // make every getUserMedia call take 2s on Alice's side
      await alice.addInitScript(() => {
        const original = navigator.mediaDevices.getUserMedia.bind(
          navigator.mediaDevices
        )
        navigator.mediaDevices.getUserMedia = constraints =>
          new Promise(resolve =>
            setTimeout(() => resolve(original(constraints)), 2000)
          )
      })

      const roomId = await createMeeting(alice)
      // join immediately, without waiting for the local preview
      await alice.getByTestId('name-input').fill('Alice')
      await alice.getByTestId('join-room').click()
      await alice.getByTestId('hang-up').waitFor()

      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      // Bob still ends up seeing Alice's video
      const bobRemote = bob.getByTestId('video-remote')
      await expect(bobRemote).toHaveCount(1, { timeout: 30_000 })
      await expectVideoPlaying(bobRemote)
    } finally {
      await contextAlice.close()
      await contextBob.close()
    }
  })
})

// Avatar placeholder: turning the camera off shows an avatar with the
// user's initial instead of a black box.
test.describe('video-off avatar', () => {
  test('remote side sees avatar when camera is off', async ({ browser }) => {
    const contextAlice = await browser.newContext()
    const contextBob = await browser.newContext()
    const alice = await contextAlice.newPage()
    const bob = await contextBob.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      const bobRemote = bob.getByTestId('video-remote')
      await expect(bobRemote).toHaveCount(1, { timeout: 30_000 })
      await expectVideoPlaying(bobRemote)

      // Alice turns her camera off: her tile on Bob's side shows the avatar
      // ringed by the spectrum.
      await alice.getByTestId('toggle-video').click()
      const avatar = bob.getByTestId('video-off-avatar')
      await expect(avatar).toBeVisible({ timeout: 15_000 })
      await expect(avatar).toContainText('A')
      await expect(avatar).toContainText('Alice')
      const wave = bob.getByTestId('circle-wave')
      await expect(wave).toBeVisible()
      const avatarBox = await avatar.boundingBox()
      const waveBox = await wave.boundingBox()
      const nameBox = await bob.getByTestId('video-off-name').boundingBox()
      expect(avatarBox).not.toBeNull()
      expect(waveBox).not.toBeNull()
      expect(nameBox).not.toBeNull()
      if (!avatarBox || !waveBox || !nameBox) {
        throw new Error('Avatar layout boxes are missing')
      }
      expect(waveBox.x).toBeGreaterThanOrEqual(avatarBox.x - 1)
      expect(waveBox.y).toBeGreaterThanOrEqual(avatarBox.y - 1)
      expect(waveBox.x + waveBox.width).toBeLessThanOrEqual(
        avatarBox.x + avatarBox.width + 1
      )
      expect(waveBox.y + waveBox.height).toBeLessThanOrEqual(
        avatarBox.y + avatarBox.height + 1
      )
      expect(nameBox.y).toBeGreaterThanOrEqual(waveBox.y + waveBox.height - 1)
    } finally {
      await contextAlice.close()
      await contextBob.close()
    }
  })
})
