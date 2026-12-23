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

  test('describes desktop meeting controls with hover labels', async ({
    page,
  }) => {
    await createMeeting(page)
    await joinRoom(page, 'Alice')

    const labels = {
      'meeting-id-copy': 'Copy meeting link',
      'toggle-speaker': 'Mute speaker',
      'speaker-select': 'Select speaker',
      'toggle-audio': 'Mute microphone',
      'audio-select': 'Select microphone',
      'toggle-video': 'Turn off camera',
      'video-select': 'Select camera',
      'toggle-background': 'Enable virtual background',
      'toggle-screen': 'Share screen',
      'screen-resolution': 'Screen Share Resolution',
      'settings-toggle': 'Settings',
      'members-toggle': 'Members',
      'chat-toggle': 'Chat',
      'hang-up': 'Hang up',
    }
    for (const [testId, label] of Object.entries(labels)) {
      await expect(page.getByTestId(testId)).toHaveAttribute('title', label)
    }

    await page.getByTestId('toggle-speaker').click()
    await expect(page.getByTestId('toggle-speaker')).toHaveAttribute(
      'title',
      'Unmute speaker'
    )
    await page.getByTestId('toggle-audio').click()
    await expect(page.getByTestId('toggle-audio')).toHaveAttribute(
      'title',
      'Unmute microphone'
    )
    await page.getByTestId('toggle-video').click()
    await expect(page.getByTestId('toggle-video')).toHaveAttribute(
      'title',
      'Turn on camera'
    )
  })

  test('prejoin preview is silent and microphone test records and replays', async ({
    page,
  }) => {
    await page.addInitScript(() => {
      const plays: { kind: string; source: string }[] = []
      Object.assign(window, { __woomMediaPlays: plays })
      const play = HTMLMediaElement.prototype.play
      HTMLMediaElement.prototype.play = function () {
        plays.push({
          kind: this.tagName.toLowerCase(),
          source: this.srcObject
            ? 'stream'
            : this.currentSrc || this.src
              ? 'file'
              : 'empty',
        })
        return play.call(this)
      }
    })
    await createMeeting(page)

    await expect(page.getByTestId('mic-test-start')).toBeEnabled({
      timeout: 30_000,
    })
    const meter = page.getByTestId('mic-test-meter')
    await expect(meter).toBeVisible()
    await expect(page.getByTestId('mic-indicator')).toHaveCount(0)
    await expect(page.getByTestId('mic-test-status')).toHaveCount(0)
    await expect
      .poll(async () => Number(await meter.getAttribute('data-level')))
      .toBeGreaterThan(0)
    const playedMedia = () =>
      page.evaluate(
        () =>
          (
            window as unknown as {
              __woomMediaPlays: { kind: string; source: string }[]
            }
          ).__woomMediaPlays
      )
    expect(
      (await playedMedia()).filter(
        media => media.kind === 'audio' && media.source === 'stream'
      )
    ).toEqual([])

    const micTest = page.getByTestId('mic-test')
    const playback = page.getByTestId('mic-test-playback')
    await page.getByTestId('mic-test-start').click()
    await expect(micTest).toHaveAttribute('data-state', 'recording')
    await expect(meter).toHaveAttribute('aria-label', 'Microphone')
    await expect(micTest).toHaveAttribute('data-state', 'playing', {
      timeout: 12_000,
    })
    await expect(meter).toHaveAttribute('aria-label', 'Playing recording')
    await expect(playback).toHaveAttribute('src', /^blob:/)
    await expect
      .poll(() =>
        playback.evaluate((element: HTMLAudioElement) => element.currentTime)
      )
      .toBeGreaterThan(0)
    await expect(micTest).toHaveAttribute('data-state', 'ready', {
      timeout: 12_000,
    })
    await expect(meter).toHaveAttribute('aria-label', 'Microphone')

    await page.getByTestId('mic-test-replay').click()
    await expect(micTest).toHaveAttribute('data-state', 'playing')
    await expect(meter).toHaveAttribute('aria-label', 'Playing recording')
    await page.getByTestId('mic-test-stop-playback').click()
    await expect(micTest).toHaveAttribute('data-state', 'ready')
    expect(
      await playback.evaluate((element: HTMLAudioElement) => element.paused)
    ).toBe(true)
    expect(
      (await playedMedia()).filter(
        media => media.kind === 'audio' && media.source === 'file'
      ).length
    ).toBeGreaterThanOrEqual(2)

    await joinRoom(page, 'Alice')
    await expect(micTest).toHaveCount(0)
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

  test('pre-fills participant name from URL', async ({ page }) => {
    const roomId = await createMeeting(page)
    const name = '集成 用户'
    await page.evaluate(() => localStorage.setItem('name', '已保存的名字'))

    await page.goto(`/${roomId}?name=${encodeURIComponent(name)}`)

    await expect(page.getByTestId('name-input')).toHaveValue(name)
    expect(new URL(page.url()).searchParams.get('name')).toBe(name)

    await page.getByTestId('join-room').click()
    await expect(page.getByTestId('hang-up')).toBeVisible()
    await expect
      .poll(() => page.evaluate(() => localStorage.getItem('name')))
      .toBe(name)
  })

  test('guides users when camera and microphone permission is denied on prejoin', async ({
    page,
  }) => {
    await page.addInitScript(() => {
      navigator.mediaDevices.getUserMedia = async () => {
        throw new DOMException('Permission denied', 'NotAllowedError')
      }
      navigator.mediaDevices.enumerateDevices = async () => []
    })
    await createMeeting(page)
    await expect(page.getByTestId('prepare-permission-guide')).toBeVisible()
    await expect(page.getByTestId('prepare-request-permission')).toBeVisible()
  })
})
