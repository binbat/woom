import { expect, test } from '@playwright/test'
import { createMeeting, getApiToken, joinRoom } from './helper'

test.describe('welcome page', () => {
  test('renders join controls', async ({ page }) => {
    await page.goto('/')

    await expect(page.getByRole('heading', { name: 'WOOM' })).toBeVisible()
    await expect(page.getByTestId('new-meeting')).toBeEnabled()
    await expect(page.getByTestId('meeting-id-input')).toHaveValue('')
    await expect(page.getByTestId('join-meeting')).toBeDisabled()
  })

  test('pre-fills meeting id from URL', async ({ page }) => {
    await page.goto('/123-456-789')

    await expect(page.getByTestId('meeting-id-input')).toHaveValue(
      '123-456-789'
    )
    await expect(page.getByTestId('join-meeting')).toBeEnabled()
    // "New Meeting" must not be available when an id is entered
    await expect(page.getByTestId('new-meeting')).toBeDisabled()
  })

  test('does not show archived meeting records', async ({ page }) => {
    let recordRequests = 0
    page.on('request', request => {
      if (new URL(request.url()).pathname === '/user/records') recordRequests++
    })
    const roomId = await createMeeting(page)
    await joinRoom(page, 'Alice')
    const headers = { Authorization: `Bearer ${await getApiToken(page)}` }
    const ended = await page.request.post(`/room/${roomId}/end`, { headers })
    expect(ended.ok()).toBe(true)
    const archived = await page.request.get('/user/records', { headers })
    expect(archived.ok()).toBe(true)
    const records = (await archived.json()) as Array<{ roomId: string }>
    expect(records.some(record => record.roomId === roomId)).toBe(true)

    await page.goto('/', { waitUntil: 'networkidle' })

    await expect(page.getByTestId('new-meeting')).toBeEnabled()
    await expect(page.getByTestId('welcome-page')).not.toContainText(
      'Meeting Records'
    )
    await expect(page.getByTestId('welcome-page')).not.toContainText(roomId)
    expect(recordRequests).toBe(0)
  })

  test('aligns settings button with join controls', async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 800 })
    await page.goto('/')

    const settings = page.getByTestId('settings-toggle')
    await expect(settings).toBeVisible()
    const settingsBox = await settings.boundingBox()
    expect(settingsBox).not.toBeNull()
    if (!settingsBox) throw new Error('Settings button is missing')

    for (const testId of [
      'new-meeting',
      'create-ai-toggle',
      'meeting-id-input',
      'join-meeting',
    ]) {
      const box = await page.getByTestId(testId).boundingBox()
      expect(box).not.toBeNull()
      if (!box) throw new Error(`${testId} is missing`)
      expect(Math.abs(box.y - settingsBox.y)).toBeLessThanOrEqual(1)
      expect(Math.abs(box.height - settingsBox.height)).toBeLessThanOrEqual(1)
    }

    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/')
    await expect(settings).toBeVisible()
    const mobileSettingsBox = await settings.boundingBox()
    const mobileJoinBox = await page.getByTestId('join-meeting').boundingBox()
    expect(mobileSettingsBox).not.toBeNull()
    expect(mobileJoinBox).not.toBeNull()
    if (!mobileSettingsBox || !mobileJoinBox) {
      throw new Error('Mobile join controls are missing')
    }
    expect(mobileSettingsBox.height).toBeGreaterThanOrEqual(44)
    expect(Math.abs(mobileJoinBox.y - mobileSettingsBox.y)).toBeLessThanOrEqual(
      1
    )
    expect(
      Math.abs(mobileJoinBox.height - mobileSettingsBox.height)
    ).toBeLessThanOrEqual(1)
  })
})
