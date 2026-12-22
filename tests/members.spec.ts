import { expect, test } from '@playwright/test'
import {
  createMeeting,
  joinMeetingFromWelcome,
  joinRoom,
  openSettings,
} from './helper'

// Member list panel and host management: the panel shows all participants
// with their media state; owner-only meeting settings live in Settings -> Meeting.
test.describe('members panel and host controls', () => {
  test('panel lists participants with roles and media state', async ({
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

      await alice.getByTestId('members-toggle').click()
      await expect(alice.getByTestId('member-row')).toHaveCount(2)
      await expect(alice.getByTestId('members-list')).toContainText('Alice')
      await expect(alice.getByTestId('members-list')).toContainText('Bob')
      await expect(alice.getByTestId('member-owner-badge')).toHaveCount(1)
      await expect(alice.getByTestId('members-count')).toHaveText('2')
      await expect(alice.getByTestId('asr-keywords-input')).toHaveCount(0)
      await expect(alice.getByTestId('recording-controls')).toHaveCount(0)
      await alice.getByTestId('members-close').click()

      await openSettings(alice)
      await alice.getByTestId('settings-tab-meeting').click()
      await expect(alice.getByTestId('asr-keywords-input')).toBeEnabled()
      await alice.getByTestId('asr-keywords-input').fill('WOOM, Live777, WOOM')
      const saved = alice.waitForResponse(
        res =>
          res.url().endsWith('/asr-keywords') &&
          res.request().method() === 'PATCH'
      )
      await alice.getByTestId('asr-keywords-save').click()
      expect((await saved).status()).toBe(204)
      await expect(alice.getByTestId('asr-keywords-save')).toBeEnabled()
      await alice.getByTestId('settings-close').click()
      await openSettings(alice)
      await alice.getByTestId('settings-tab-meeting').click()
      await expect(alice.getByTestId('asr-keywords-input')).toHaveValue(
        'WOOM, Live777'
      )
      await alice.getByTestId('settings-close').click()

      await openSettings(bob)
      await expect(bob.getByTestId('settings-tab-meeting')).toHaveCount(0)
      await bob.getByTestId('settings-close').click()
      await bob.getByTestId('members-toggle').click()
      await expect(bob.getByTestId('asr-keywords-input')).toHaveCount(0)
      await expect(bob.getByTestId('recording-controls')).toHaveCount(0)

      // both published media by default: mic-on icons appear (may take a
      // moment until presence snapshots arrive)
      await alice.getByTestId('members-toggle').click()
      await expect(alice.getByTestId('member-mic-on').first()).toBeVisible({
        timeout: 15_000,
      })
    } finally {
      await contextAlice.close()
      await contextBob.close()
    }
  })

  test('owner can mute all and remove a participant', async ({ browser }) => {
    const contextAlice = await browser.newContext()
    const contextBob = await browser.newContext()
    const alice = await contextAlice.newPage()
    const bob = await contextBob.newPage()

    try {
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      await alice.getByTestId('members-toggle').click()
      await expect(alice.getByTestId('member-row')).toHaveCount(2)

      // mute all: Bob mutes himself on the next snapshot, visible as mic-off
      await alice.getByTestId('mute-all').click()
      await expect(alice.getByTestId('member-mic-off').first()).toBeVisible({
        timeout: 15_000,
      })

      // remove Bob: he is hung up back to the prepare page automatically,
      // and disappears from the list
      await bob.getByTestId('chat-toggle').waitFor()
      await alice.getByTestId('member-kick').first().click()
      await expect(bob.getByTestId('join-room')).toBeVisible({
        timeout: 15_000,
      })
      await expect(alice.getByTestId('member-row')).toHaveCount(1, {
        timeout: 15_000,
      })
      await expect(alice.getByTestId('members-count')).toHaveText('1')
    } finally {
      await contextAlice.close()
      await contextBob.close()
    }
  })
})
