import { expect, type Page, test } from '@playwright/test'
import { expectVideoPlaying, getApiToken, ROOM_ID_PATTERN } from '../helper'

async function signInAsDevUser(page: Page, sub: string) {
  await expect(page.getByTestId(`dev-oidc-user-${sub}`)).toBeVisible()
  await page.getByTestId(`dev-oidc-user-${sub}`).click()
}

test.describe('OIDC login flow', () => {
  test('supports Welcome sign-in, typed room retention, invited WebRTC join, multi-device ownership, and sign-out', async ({
    browser,
  }) => {
    const aliceCtx = await browser.newContext()
    const bobCtx = await browser.newContext()
    const aliceDevice2Ctx = await browser.newContext()
    try {
      const alice = await aliceCtx.newPage()

      // Anonymous signup must be rejected when OIDC is enabled.
      const anonResp = await alice.request.post('/user/')
      expect(anonResp.status()).toBe(403)

      // Welcome shows OIDC sign-in bar and completes redirect through dev-oidc.
      await alice.goto('/')
      await expect(alice.getByTestId('oidc-auth-bar')).toBeVisible()
      await alice.getByTestId('oidc-sign-in').click()
      await signInAsDevUser(alice, 'alice')
      await expect(alice.getByTestId('oidc-user')).toContainText('Alice')
      await expect(alice.getByTestId('oidc-sign-out')).toBeVisible()

      // Create a room and confirm profile display name is pre-filled.
      await alice.getByTestId('new-meeting').click()
      await expect(alice).toHaveURL(ROOM_ID_PATTERN)
      const roomId = alice.url().split('/').pop()
      if (!roomId) throw new Error('Meeting id missing from URL')
      await expect(alice.getByTestId('name-input')).toHaveValue('Alice')
      await alice.getByTestId('join-room').click()
      await expect(alice.getByTestId('hang-up')).toBeVisible()
      const aliceId = await alice.evaluate(() => localStorage.getItem('stream'))
      expect(aliceId).toMatch(/^oidc:[a-f0-9]{64}$/)

      // Bob opens the invited meeting URL directly while signed out, logs in, and joins.
      const bob = await bobCtx.newPage()
      await bob.goto(`/${roomId}`)
      await signInAsDevUser(bob, 'bob')
      await expect(bob).toHaveURL(new RegExp(`/${roomId}$`))
      await expect(bob.getByTestId('name-input')).toHaveValue('Bob')
      await bob.getByTestId('join-room').click()
      await expect(bob.getByTestId('hang-up')).toBeVisible()
      await expectVideoPlaying(bob.getByTestId('video-remote').first())
      await expectVideoPlaying(alice.getByTestId('video-remote').first())

      // A second browser context for Alice keeps the same owner identity and can end & view records.
      const alice2 = await aliceDevice2Ctx.newPage()
      await alice2.goto('/')
      await alice2.getByTestId('meeting-id-input').fill(roomId)
      await alice2.getByTestId('join-meeting').click()
      await signInAsDevUser(alice2, 'alice')
      await expect(alice2).toHaveURL(new RegExp(`/${roomId}$`))
      await expect(alice2.getByTestId('name-input')).toHaveValue('Alice')
      const alice2Id = await alice2.evaluate(() =>
        localStorage.getItem('stream')
      )
      expect(alice2Id).toBe(aliceId)

      const alice2Token = await getApiToken(alice2)
      const endResp = await alice2.request.post(`/room/${roomId}/end`, {
        headers: { Authorization: `Bearer ${alice2Token}` },
      })
      expect(endResp.ok()).toBe(true)

      await alice2.goto(`/${roomId}/records`)
      await expect(alice2.getByTestId('records-section')).toBeVisible()

      // Bob is not the owner and cannot view room records.
      const bobToken = await getApiToken(bob)
      const bobRecordsResp = await bob.request.get(`/room/${roomId}/records`, {
        headers: { Authorization: `Bearer ${bobToken}` },
      })
      expect(bobRecordsResp.status()).toBe(403)
      await bob.goto(`/${roomId}/records`)
      await expect(bob.getByTestId('records-section')).toHaveCount(0)

      // Sign-out clears the session and returns the Welcome bar to signed-out state.
      await alice2.goto('/')
      await expect(alice2.getByTestId('oidc-sign-out')).toBeVisible()
      await alice2.getByTestId('oidc-sign-out').click()
      await expect(alice2.getByTestId('oidc-sign-in')).toBeVisible()
      expect(await alice2.evaluate(() => localStorage.getItem('token'))).toBe(
        null
      )
    } finally {
      await aliceCtx.close()
      await bobCtx.close()
      await aliceDevice2Ctx.close()
    }
  })

  test('replaces a stale anonymous localStorage token via OIDC redirect', async ({
    browser,
  }) => {
    const context = await browser.newContext()
    try {
      const page = await context.newPage()
      await page.goto('/')
      await page.evaluate(() => {
        localStorage.setItem('token', 'legacy.anonymous.token')
        localStorage.setItem('stream', 'legacy-anon-id')
      })
      await page.goto('/123-456-789')
      await signInAsDevUser(page, 'carol')
      await expect(page).toHaveURL(/\/123-456-789$/)
      await expect(page.getByTestId('name-input')).toHaveValue('Carol')
      const stream = await page.evaluate(() => localStorage.getItem('stream'))
      expect(stream).toMatch(/^oidc:[a-f0-9]{64}$/)
    } finally {
      await context.close()
    }
  })
})
