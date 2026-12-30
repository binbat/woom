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
    await page.getByTestId('leave-meeting').click()
    await expect(page.getByTestId('join-room')).toBeVisible()
  })

  test('failed end-for-all keeps the choice open with a visible error', async ({
    page,
  }) => {
    await page.route('**/room/*/end', route =>
      route.fulfill({ status: 500, body: 'boom' })
    )
    await createMeeting(page)
    await joinRoom(page, 'Alice')

    await page.getByTestId('hang-up').click()
    await page.getByTestId('end-meeting-for-all').click()
    await expect(page.getByTestId('end-meeting-error')).toBeVisible()
    await expect(page.getByTestId('hangup-choice')).toBeVisible()
    // Retrying is possible and leaving still works afterwards.
    await expect(page.getByTestId('end-meeting-for-all')).toBeEnabled()
    await page.getByTestId('leave-meeting').click()
    await expect(page.getByTestId('join-room')).toBeVisible()
  })

  test('describes desktop meeting controls with hover labels', async ({
    page,
  }) => {
    await mockDisplayMedia(page)
    await createMeeting(page)
    await joinRoom(page, 'Alice')
    await expectVideoPlaying(page.getByTestId('video-self'))
    await expect(page.getByTestId('toggle-background')).toBeEnabled({
      timeout: 30_000,
    })

    const tooltip = page.getByTestId('control-tooltip')
    await page.mouse.move(0, 0)
    await expect(tooltip).toHaveCount(0)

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
      'screen-resolution': 'Select screen share resolution',
      'settings-toggle': 'Settings',
      'members-toggle': 'Members',
      'chat-toggle': 'Chat',
      'hang-up': 'Hang up',
    }
    for (const [testId, label] of Object.entries(labels)) {
      const control = page.getByTestId(testId)
      await control.hover()
      await expect(tooltip).toBeVisible()
      await expect(tooltip).toHaveText(label)
      const [tooltipBox, controlBox] = await Promise.all([
        tooltip.boundingBox(),
        control.boundingBox(),
      ])
      expect(tooltipBox).not.toBeNull()
      expect(controlBox).not.toBeNull()
      if (!tooltipBox || !controlBox) {
        throw new Error(`Missing bounding box for ${testId}`)
      }
      expect(tooltipBox.y + tooltipBox.height).toBeLessThanOrEqual(controlBox.y)
    }

    await page.getByTestId('participant-pin').hover()
    await expect(tooltip).toHaveText('Pin Alice')
    await page.getByTestId('stream-details-toggle').hover()
    await expect(tooltip).toHaveText('View connection details for Alice')
    await page.getByTestId('video-self').hover()
    await page.getByTestId('fullscreen-toggle').hover()
    await expect(tooltip).toHaveText('Enter fullscreen')

    await page.getByTestId('meeting-id-copy').hover()
    await page.getByTestId('meeting-id-copy').click()
    await expect(tooltip).toHaveText('Copied')

    await page.getByTestId('toggle-background').hover()
    await page.getByTestId('toggle-background').click()
    await expect(tooltip).toHaveText('Disable virtual background', {
      timeout: 30_000,
    })
    await page.getByTestId('toggle-background').click()
    await expect(tooltip).toHaveText('Enable virtual background', {
      timeout: 30_000,
    })

    await page.getByTestId('toggle-screen').hover()
    await page.getByTestId('toggle-screen').click()
    await expect(tooltip).toHaveText('Stop sharing')
    await page.getByTestId('toggle-screen').click()
    await expect(tooltip).toHaveText('Share screen')

    await page.getByTestId('toggle-speaker').hover()
    await page.getByTestId('toggle-speaker').click()
    await expect(tooltip).toHaveText('Unmute speaker')

    await page.getByTestId('toggle-audio').hover()
    await page.getByTestId('toggle-audio').click()
    await expect(tooltip).toHaveText('Unmute microphone')

    await page.getByTestId('toggle-video').hover()
    await page.getByTestId('toggle-video').click()
    await expect(tooltip).toHaveText('Turn on camera')

    const bgControl = page.getByTestId('toggle-background')
    await expect(bgControl).toBeDisabled()
    const bgBox = await bgControl.boundingBox()
    if (!bgBox) throw new Error('toggle-background bounding box missing')
    await page.mouse.move(bgBox.x + bgBox.width / 2, bgBox.y + bgBox.height / 2)
    await expect(tooltip).toBeVisible()
    await expect(tooltip).toHaveText('Enable virtual background')

    await page.getByTestId('settings-toggle').click()
    await page.getByTestId('language-select').selectOption('zh-CN')
    await page.getByTestId('settings-close').click()
    await page.getByTestId('toggle-video').hover()
    await expect(tooltip).toHaveText('开启摄像头')
    await page.getByTestId('toggle-video').click()
    await expect(tooltip).toHaveText('关闭摄像头')
    await page.getByTestId('screen-resolution').hover()
    await expect(tooltip).toHaveText('选择屏幕共享分辨率')

    await page.mouse.move(0, 0)
    await expect(tooltip).toHaveCount(0)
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

  test('keeps the camera mirrored alongside unmirrored screen sharing', async ({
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
    await expect(selfVideo).toHaveCSS('transform', mirrored)
    await expectVideoPlaying(selfVideo)
    const presentation = page
      .getByTestId('presentation-player')
      .getByTestId('video-remote')
    await expectVideoPlaying(presentation)
    await expect(presentation).toHaveCSS('transform', 'none')

    await toggle.click()
    await expect(toggle).toHaveAttribute('data-active', 'false')
    await expect(selfVideo).toHaveCSS('transform', mirrored)
    await expectVideoPlaying(selfVideo)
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

  test('does not repeatedly request denied permissions on device changes', async ({
    page,
  }) => {
    await page.addInitScript(() => {
      const state = { requests: [] as string[], enumerations: 0 }
      Object.assign(window, { __deniedMediaRequests: state })
      const devices = [
        {
          deviceId: 'microphone-under-test',
          kind: 'audioinput',
          label: '',
          groupId: 'test',
          toJSON() {
            return this
          },
        },
        {
          deviceId: 'camera-under-test',
          kind: 'videoinput',
          label: '',
          groupId: 'test',
          toJSON() {
            return this
          },
        },
      ] as MediaDeviceInfo[]
      navigator.mediaDevices.enumerateDevices = async () => {
        state.enumerations++
        return devices
      }
      navigator.mediaDevices.getUserMedia = async constraints => {
        state.requests.push(
          [constraints?.audio ? 'audio' : '', constraints?.video ? 'video' : '']
            .filter(Boolean)
            .join('+')
        )
        if (state.requests.length < 20) {
          setTimeout(() => {
            navigator.mediaDevices.dispatchEvent(new Event('devicechange'))
          })
        }
        throw new DOMException('Permission denied', 'NotAllowedError')
      }
    })
    const readState = () =>
      page.evaluate(() => {
        return (
          window as unknown as Window & {
            __deniedMediaRequests: {
              requests: string[]
              enumerations: number
            }
          }
        ).__deniedMediaRequests
      })

    await createMeeting(page)
    await expect(page.getByTestId('prepare-permission-guide')).toBeVisible()
    await expect
      .poll(async () => (await readState()).requests)
      .toEqual(['audio+video', 'audio', 'video'])

    const enumerations = (await readState()).enumerations
    await page.evaluate(() => {
      navigator.mediaDevices.dispatchEvent(new Event('devicechange'))
    })
    await expect
      .poll(async () => (await readState()).enumerations)
      .toBeGreaterThan(enumerations)
    expect((await readState()).requests).toEqual([
      'audio+video',
      'audio',
      'video',
    ])
  })
})
