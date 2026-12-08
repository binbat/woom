import { expect, test } from '@playwright/test'
import {
  createMeeting,
  getApiToken,
  getStreamId,
  joinMeetingFromWelcome,
  joinRoom,
  openSettings,
} from './helper'

const CAPTION_TOKEN = 'e2e-caption-9f6c2a84d17b43e0a5c98f21e6d04b7a'

test('meeting creation and owner settings persist AI choices; guests are read-only', async ({
  page,
  browser,
}) => {
  await page.goto('/')
  await page.getByTestId('create-ai-toggle').click()
  await expect(page.getByTestId('create-ai-correction')).toBeVisible()
  await page.getByTestId('create-ai-correction').selectOption('off')
  await page.getByTestId('new-meeting').click()
  await expect(page.getByTestId('join-room')).toBeVisible()
  const room = page.url().split('/').pop()
  if (!room) throw new Error('Room id missing')
  await joinRoom(page, 'AI owner')
  await openSettings(page)
  // Meeting AI choices are shared meeting configuration, never personal
  // preferences: they must not appear in the settings dialog.
  await expect(page.getByTestId('meeting-ai-settings')).toHaveCount(0)
  await expect(page.getByTestId('meeting-ai-correction')).toHaveCount(0)
  await expect(page.getByTestId('caption-language-select')).toBeVisible()
  await page.getByTestId('settings-close').click()
  await page.getByTestId('members-toggle').click()
  await page.getByTestId('members-meeting-ai-toggle').click()
  await expect(page.getByTestId('meeting-ai-correction')).toHaveValue('off')
  await page.getByTestId('meeting-ai-correction').selectOption('')
  await page.getByTestId('meeting-ai-save').click()
  await expect(page.getByTestId('meeting-ai-saved')).toBeVisible()
  const info = await page.request.get(`/room/${room}`, {
    headers: { Authorization: `Bearer ${await getApiToken(page)}` },
  })
  const state = await info.json()
  expect(state.meeting.aiVersion).toBe(2)
  expect(state.meeting.ai.correction).toBe('')
  await page.getByTestId('members-meeting-ai-toggle').click()
  await page.getByTestId('members-meeting-ai-toggle').click()
  await expect(page.getByTestId('meeting-ai-correction')).toHaveValue('')

  const context = await browser.newContext()
  const guest = await context.newPage()
  try {
    await joinMeetingFromWelcome(guest, room)
    await joinRoom(guest, 'AI guest')
    await openSettings(guest)
    await expect(guest.getByTestId('meeting-ai-settings')).toHaveCount(0)
    await expect(guest.getByTestId('caption-language-select')).toBeVisible()
    await guest.getByTestId('settings-close').click()
    await guest.getByTestId('members-toggle').click()
    await expect(guest.getByTestId('members-meeting-ai-toggle')).toHaveCount(0)
  } finally {
    await context.close()
  }
})

test('meeting records send the chosen generation model', async ({ page }) => {
  const room = await createMeeting(page)
  await joinRoom(page, 'Record owner')
  const headers = { Authorization: `Bearer ${await getApiToken(page)}` }
  const caption = await page.request.post(`/room/${room}/caption`, {
    headers: { Authorization: `Bearer ${CAPTION_TOKEN}` },
    data: {
      id: 'model-selection-caption',
      userId: await getStreamId(page),
      text: 'Discuss models',
      isFinal: true,
    },
  })
  expect(caption.status()).toBe(201)
  expect((await page.request.post(`/room/${room}/end`, { headers })).ok()).toBe(
    true
  )
  await page.goto(`/${room}`)
  await page.getByTestId('record-expand').click()
  await page.route('**/ai/models', route =>
    route.fulfill({
      json: {
        realtimeAsr: [],
        correction: [],
        translation: [],
        transcription: [],
        minutes: [{ id: 'primary', label: 'Configured meeting model' }],
        cleanup: [{ id: 'secondary', label: 'Configured cleanup model' }],
      },
    })
  )
  await page.getByTestId('record-ai-toggle').click()
  await page.getByTestId('record-ai-minutes').selectOption('primary')
  await page.route(`**/room/${room}/records/*/minutes?*`, route => {
    expect(new URL(route.request().url()).searchParams.get('modelId')).toBe(
      'primary'
    )
    return route.fulfill({
      json: { minutes: 'Selected model minutes', cached: false },
    })
  })
  await page.getByTestId('record-minutes').click()
  await expect(page.getByTestId('minutes-content')).toContainText(
    'Selected model minutes'
  )
})

test('opening AI options while creating a meeting keeps one owner identity', async ({
  page,
}) => {
  let releaseLogin = () => {}
  const gate = new Promise<void>(resolve => {
    releaseLogin = resolve
  })
  let logins = 0
  await page.route('**/user/', async route => {
    logins += 1
    await gate
    await route.continue()
  })
  await page.goto('/')
  await page.getByTestId('create-ai-toggle').click()
  await page.getByTestId('new-meeting').click()
  releaseLogin()
  await expect(page.getByTestId('join-room')).toBeVisible()
  const room = page.url().split('/').pop()
  const response = await page.request.get(`/room/${room}`, {
    headers: { Authorization: `Bearer ${await getApiToken(page)}` },
  })
  expect((await response.json()).owner).toBe(await getStreamId(page))
  expect(logins).toBe(1)
})
