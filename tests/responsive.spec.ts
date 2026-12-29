import { expect, test } from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  joinRoom,
  mockDisplayMedia,
  openMobileActions,
  openSettings,
} from './helper'

test('welcome controls stay in two deliberate rows on narrow phones', async ({
  page,
}) => {
  await page.goto('/')
  for (const viewport of [
    { width: 375, height: 812 },
    { width: 320, height: 700 },
  ]) {
    await page.setViewportSize(viewport)
    const newMeeting = await page.getByTestId('new-meeting').boundingBox()
    const input = await page.getByTestId('meeting-id-input').boundingBox()
    const join = await page.getByTestId('join-meeting').boundingBox()
    const settings = await page.getByTestId('settings-toggle').boundingBox()
    if (!newMeeting || !input || !join || !settings) {
      throw new Error('Welcome controls are missing')
    }
    expect(newMeeting.y).toBeLessThan(join.y)
    expect(Math.abs(input.y - join.y)).toBeLessThanOrEqual(1)
    expect(Math.abs(settings.y - join.y)).toBeLessThanOrEqual(1)
    expect(input.width).toBeGreaterThanOrEqual(120)
    expect(input.x + input.width).toBeLessThanOrEqual(viewport.width)
    expect(settings.x + settings.width).toBeLessThanOrEqual(viewport.width)
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth
      )
    ).toBe(true)
  }
})

test('landscape prejoin keeps the primary action and compact controls visible', async ({
  page,
}) => {
  await page.setViewportSize({ width: 812, height: 375 })
  await createMeeting(page)
  const join = page.getByTestId('join-room')
  await expect(join).toBeInViewport()
  const joinBox = await join.boundingBox()
  expect(joinBox).not.toBeNull()
  if (!joinBox) throw new Error('Join button is missing')
  expect(joinBox.y).toBeGreaterThanOrEqual(0)
  expect(joinBox.y + joinBox.height).toBeLessThanOrEqual(375)

  const devicePanel = page.getByTestId('prepare-device-panel')
  const audioBox = await devicePanel.getByTestId('toggle-audio').boundingBox()
  const videoBox = await devicePanel.getByTestId('toggle-video').boundingBox()
  const moreBox = await devicePanel.getByTestId('more-toggle').boundingBox()
  if (!audioBox || !videoBox || !moreBox) {
    throw new Error('Compact prejoin device controls are missing')
  }
  expect(videoBox.x - (audioBox.x + audioBox.width)).toBeGreaterThanOrEqual(4)
  expect(moreBox.x - (videoBox.x + videoBox.width)).toBeGreaterThanOrEqual(4)

  await page.setViewportSize({ width: 768, height: 1024 })
  await expect(devicePanel.getByTestId('audio-select')).toBeVisible()
  await expect(devicePanel.getByTestId('video-select')).toBeVisible()
  await expect(devicePanel.getByTestId('more-toggle')).toBeHidden()
  const tabletPanelBox = await devicePanel.boundingBox()
  const tabletSettingsBox = await devicePanel
    .getByTestId('settings-toggle')
    .boundingBox()
  if (!tabletPanelBox || !tabletSettingsBox) {
    throw new Error('Tablet prejoin controls are missing')
  }
  expect(tabletSettingsBox.x + tabletSettingsBox.width).toBeLessThanOrEqual(
    tabletPanelBox.x + tabletPanelBox.width + 1
  )

  await page.setViewportSize({ width: 1280, height: 800 })
  const desktopPanelBox = await devicePanel.boundingBox()
  const desktopSettingsBox = await devicePanel
    .getByTestId('settings-toggle')
    .boundingBox()
  if (!desktopPanelBox || !desktopSettingsBox) {
    throw new Error('Desktop prejoin controls are missing')
  }
  expect(desktopSettingsBox.x + desktopSettingsBox.width).toBeLessThanOrEqual(
    desktopPanelBox.x + desktopPanelBox.width + 1
  )

  await page.setViewportSize({ width: 812, height: 375 })
  await joinRoom(page, 'Alice')
  await expect(page.getByTestId('more-toggle')).toBeVisible()
  await expect(page.getByTestId('meeting-id')).toBeHidden()
  const controls = await page.getByTestId('meeting-controls').boundingBox()
  expect(controls).not.toBeNull()
  if (!controls) throw new Error('Meeting controls are missing')
  expect(controls.height).toBeLessThanOrEqual(70)
  await expect(page.getByTestId('meeting-shell')).toHaveAttribute(
    'style',
    /safe-area-inset-(top|right|left)/
  )
})

for (const viewport of [
  { width: 812, height: 375 },
  { width: 800, height: 600 },
]) {
  test(`presentation and filmstrip fit the short viewport at ${viewport.width}x${viewport.height}`, async ({
    page,
  }) => {
    await page.setViewportSize(viewport)
    await mockDisplayMedia(page)
    await createMeeting(page)
    await joinRoom(page, 'Alice')
    await openMobileActions(page)
    await page.getByTestId('mobile-toggle-screen').click()
    const presentation = page.getByTestId('presentation-player')
    await expectVideoPlaying(presentation.getByTestId('video-remote'))

    const stage = await page.getByTestId('video-stage').boundingBox()
    const main = await presentation.boundingBox()
    const grid = await page.getByTestId('video-grid').boundingBox()
    if (!stage || !main || !grid) throw new Error('Video layout is missing')
    for (const bounds of [main, grid]) {
      expect(bounds.x).toBeGreaterThanOrEqual(stage.x - 1)
      expect(bounds.y).toBeGreaterThanOrEqual(stage.y - 1)
      expect(bounds.x + bounds.width).toBeLessThanOrEqual(
        stage.x + stage.width + 1
      )
      expect(bounds.y + bounds.height).toBeLessThanOrEqual(
        stage.y + stage.height + 1
      )
    }
    expect(
      main.x + main.width <= grid.x + 1 || main.y + main.height <= grid.y + 1
    ).toBe(true)
  })
}

for (const viewport of [
  { width: 375, height: 812 },
  { width: 812, height: 375 },
]) {
  test(`meeting settings and participant rows remain reachable at ${viewport.width}x${viewport.height}`, async ({
    page,
  }) => {
    await page.setViewportSize(viewport)
    await createMeeting(page)
    await joinRoom(page, 'Alice')
    await openSettings(page)
    await page.getByTestId('settings-tab-meeting').click()
    await expect(page.getByTestId('recording-controls')).toBeVisible()
    await expect(page.getByTestId('meeting-ai-realtimeAsr')).toHaveCount(1)

    const content = page.getByTestId('settings-content')
    await expect
      .poll(() => content.evaluate(element => element.scrollHeight))
      .toBeGreaterThan(0)
    const save = page.getByTestId('meeting-ai-save')
    await save.scrollIntoViewIfNeeded()
    await expect(save).toBeInViewport()
    const keywordSave = page.getByTestId('asr-keywords-save')
    await keywordSave.scrollIntoViewIfNeeded()
    await expect(keywordSave).toBeInViewport()
    await page.getByTestId('settings-close').click()
    await expect(page.getByTestId('settings-dialog')).toHaveCount(0)

    await page.getByTestId('members-toggle').click()
    const member = page.getByTestId('member-row').first()
    await member.scrollIntoViewIfNeeded()
    await expect(member).toBeInViewport()
    await page.getByTestId('members-close').click()
    await expect(page.getByTestId('members-dialog')).toHaveCount(0)
  })
}

test('recording indicators stay in the status row at short and 4K sizes', async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 800 })
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Recorder')
  await expect(page.getByTestId('toggle-record')).toHaveCount(0)
  await openSettings(page)
  await page.getByTestId('settings-tab-meeting').click()
  await expect(page.getByTestId('recording-controls')).toBeVisible()
  await expect(page.getByTestId('toggle-record')).toBeVisible()
  await expect(page.getByTestId('toggle-audio-record')).toBeVisible()
  await expect(page.getByTestId('toggle-minutes-record')).toBeVisible()
  await page.getByTestId('toggle-record').click()
  await expect(page.getByTestId('recording-indicator')).toBeVisible()
  await expect(page.getByTestId('toggle-record')).toHaveAttribute(
    'aria-pressed',
    'true'
  )
  await expect(page.getByTestId('toggle-record')).toContainText('Meeting video')
  await expect(page.getByTestId('toggle-record')).toContainText('On')
  await expect(page.getByTestId('toggle-record')).not.toContainText('Stop')
  await page.getByTestId('settings-close').click()

  for (const viewport of [
    { width: 812, height: 375, overlay: true },
    { width: 3840, height: 2160, overlay: false },
  ]) {
    await page.setViewportSize(viewport)
    if (viewport.width < 1024) {
      await expect(page.getByTestId('mobile-meeting-id-copy')).toBeVisible()
      await expect(page.getByTestId('mobile-meeting-id')).toHaveText(roomId)
      await openMobileActions(page)
      await expect(page.getByTestId('mobile-copy-meeting-link')).toBeVisible()
      await page.getByTestId('more-close').click()
    }
    const status = await page.getByTestId('layout-controls').boundingBox()
    const indicators = await page
      .getByTestId('recording-indicators')
      .boundingBox()
    const tile = await page.getByTestId('video-tile').first().boundingBox()
    if (!status || !indicators || !tile) throw new Error('Status UI is missing')
    expect(indicators.y).toBeGreaterThanOrEqual(status.y - 1)
    expect(indicators.y + indicators.height).toBeLessThanOrEqual(
      status.y + status.height + 1
    )
    if (viewport.overlay) {
      // short landscape: the status row overlays the stage, so tiles extend
      // beneath it and reclaim its height
      expect(tile.y).toBeLessThan(status.y + status.height)
    } else {
      expect(
        indicators.x + indicators.width <= tile.x + 1 ||
          indicators.x >= tile.x + tile.width - 1 ||
          indicators.y + indicators.height <= tile.y + 1 ||
          indicators.y >= tile.y + tile.height - 1
      ).toBe(true)
    }
  }
})

test('2K and 4K scale settings and controls proportionally', async ({
  page,
}) => {
  for (const viewport of [
    { width: 1920, height: 1080, rem: 16 },
    { width: 2560, height: 1440, rem: 20 },
    { width: 3200, height: 1800, rem: 22 },
    { width: 3840, height: 2160, rem: 24 },
  ]) {
    await page.setViewportSize(viewport)
    await page.goto('/')
    await expect
      .poll(() =>
        page.evaluate(() =>
          parseFloat(getComputedStyle(document.documentElement).fontSize)
        )
      )
      .toBe(viewport.rem)
    await openSettings(page)
    const dialog = await page.getByTestId('settings-dialog').boundingBox()
    if (!dialog) throw new Error('Settings dialog is missing')
    expect(dialog.width).toBe(42 * viewport.rem)
    expect(dialog.height).toBe(30 * viewport.rem)
    await page.getByTestId('settings-close').click()
  }
})
