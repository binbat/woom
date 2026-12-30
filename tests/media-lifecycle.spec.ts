import {
  devices,
  expect,
  type Locator,
  type Page,
  test,
} from '@playwright/test'
import {
  createMeeting,
  expectVideoPlaying,
  getApiToken,
  getStreamId,
  joinMeetingFromWelcome,
  joinRoom,
  mockDisplayMedia,
  openMobileActions,
} from './helper'

async function mockSwitchableCameras(
  page: Page,
  failureMode:
    | 'first-abort'
    | 'target-unavailable'
    | 'restore-fails'
    | 'permission-denied'
    | 'unsupported-device-id'
    | 'ignored-facing-mode'
    | 'missing-facing-mode'
) {
  await page.addInitScript(mode => {
    const mediaDevices = navigator.mediaDevices
    const originalGetUserMedia = mediaDevices.getUserMedia.bind(mediaDevices)
    const originalEnumerateDevices =
      mediaDevices.enumerateDevices.bind(mediaDevices)
    const state = {
      backAttempts: 0,
      backDeviceIdAttempts: 0,
      backFacingModeAttempts: 0,
      oldTrackReadyStateOnFirstBack: '',
      oldTrackReadyStateOnRetry: '',
      activeCameraTrack: undefined as MediaStreamTrack | undefined,
      sourceClone: undefined as MediaStreamTrack | undefined,
      audioTrack: undefined as MediaStreamTrack | undefined,
      trackReplacements: [] as string[],
      videoReplacementSettings: [] as {
        deviceId?: string
        facingMode?: string
      }[],
    }
    Object.assign(window, { __cameraSwitchTest: state })

    const firstConstraintValue = (
      constraint: string | string[] | ConstrainDOMStringParameters | undefined
    ) => {
      if (typeof constraint === 'string') return constraint
      if (Array.isArray(constraint)) return constraint[0]
      return constraint?.exact || constraint?.ideal
    }

    const originalReplaceTrack = RTCRtpSender.prototype.replaceTrack
    RTCRtpSender.prototype.replaceTrack = function (track) {
      if (track) {
        state.trackReplacements.push(track.kind)
        if (track.kind === 'video') {
          const settings = track.getSettings()
          state.videoReplacementSettings.push({
            deviceId: settings.deviceId,
            facingMode: settings.facingMode,
          })
        }
      }
      return originalReplaceTrack.call(this, track)
    }

    const originalClone = MediaStreamTrack.prototype.clone
    MediaStreamTrack.prototype.clone = function () {
      const track = originalClone.call(this)
      if (track.kind === 'video') state.sourceClone = track
      return track
    }

    mediaDevices.enumerateDevices = async () => {
      const devices = await originalEnumerateDevices()
      const videoInputs = [
        ...devices.filter(device => device.kind !== 'videoinput'),
        {
          deviceId: 'camera-front',
          kind: 'videoinput',
          label: 'Front Camera',
          groupId: 'camera-group',
          toJSON() {
            return this
          },
        },
        {
          deviceId: 'camera-back',
          kind: 'videoinput',
          label: 'Back Camera',
          groupId: 'camera-group',
          toJSON() {
            return this
          },
        },
      ]
      return (
        mode === 'ignored-facing-mode'
          ? videoInputs.filter(
              device =>
                device.kind !== 'videoinput' ||
                device.deviceId === 'camera-front'
            )
          : videoInputs
      ) as MediaDeviceInfo[]
    }

    mediaDevices.getUserMedia = async constraints => {
      const video = constraints?.video
      const videoConstraints = typeof video === 'object' ? video : undefined
      const deviceConstraint = videoConstraints?.deviceId
      const facingConstraint = videoConstraints?.facingMode
      const requestedDeviceId = firstConstraintValue(deviceConstraint)
      const requestedFacingMode = firstConstraintValue(facingConstraint)
      const cameraId =
        mode === 'ignored-facing-mode'
          ? 'camera-front'
          : requestedDeviceId ||
            (requestedFacingMode === 'user' ? 'camera-front' : 'camera-back')

      if (videoConstraints && cameraId === 'camera-back') {
        state.backAttempts++
        if (requestedDeviceId) state.backDeviceIdAttempts++
        if (requestedFacingMode) state.backFacingModeAttempts++
        if (state.backAttempts === 1) {
          state.oldTrackReadyStateOnFirstBack =
            state.sourceClone?.readyState ||
            state.activeCameraTrack?.readyState ||
            ''
        } else if (state.backAttempts === 2) {
          state.oldTrackReadyStateOnRetry =
            state.sourceClone?.readyState ||
            state.activeCameraTrack?.readyState ||
            ''
        }

        if (mode === 'first-abort' && state.backAttempts === 1) {
          throw new DOMException('Timeout starting video source', 'AbortError')
        }
        if (mode === 'permission-denied' && state.backAttempts === 1) {
          throw new DOMException('Permission denied', 'NotAllowedError')
        }
        if (mode === 'unsupported-device-id' && requestedDeviceId) {
          throw new DOMException(
            'Device selection is unsupported',
            'OverconstrainedError'
          )
        }
        if (mode === 'target-unavailable' || mode === 'restore-fails') {
          throw new DOMException('Camera source is busy', 'NotReadableError')
        }
      }

      if (
        mode === 'restore-fails' &&
        videoConstraints &&
        cameraId === 'camera-front' &&
        state.activeCameraTrack?.readyState === 'ended'
      ) {
        throw new DOMException('Camera source is busy', 'NotReadableError')
      }

      let actualVideo = video
      if (videoConstraints) {
        actualVideo = { ...videoConstraints }
        delete actualVideo.deviceId
        delete actualVideo.facingMode
      }
      const stream = await originalGetUserMedia({
        ...constraints,
        video: actualVideo,
      })
      const track = stream.getVideoTracks()[0]
      if (videoConstraints && track) {
        const actualSettings = track.getSettings.bind(track)
        Object.defineProperty(track, 'getSettings', {
          value: () => ({
            ...actualSettings(),
            deviceId: cameraId,
            facingMode:
              mode === 'missing-facing-mode'
                ? undefined
                : cameraId === 'camera-front'
                  ? 'user'
                  : 'environment',
          }),
        })
        state.activeCameraTrack = track
      }
      if (constraints?.video === false && constraints.audio) {
        state.audioTrack = stream.getAudioTracks()[0]
      }
      return stream
    }
  }, failureMode)
}

async function holdFirstCamera(page: Page) {
  await page.addInitScript(() => {
    const getUserMedia = navigator.mediaDevices.getUserMedia.bind(
      navigator.mediaDevices
    )
    let cameraRequestCount = 0
    Object.assign(window, { __cameraRequestCount: 0 })
    navigator.mediaDevices.getUserMedia = async constraints => {
      const video = constraints?.video
      if (typeof video === 'object' && video.deviceId) {
        cameraRequestCount++
        Object.assign(window, { __cameraRequestCount: cameraRequestCount })
        if (cameraRequestCount === 1) {
          await new Promise<void>(resolve => {
            Object.assign(window, { __releaseCamera: resolve })
          })
        }
      }
      return getUserMedia(constraints)
    }
  })
}

test.describe('device and media lifecycle', () => {
  test('retries a timed-out camera switch after releasing the old source', async ({
    browser,
  }) => {
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    const publishRequests: string[] = []
    page.on('request', request => {
      if (
        request.method() === 'POST' &&
        new URL(request.url()).pathname.startsWith('/whip/')
      ) {
        publishRequests.push(request.url())
      }
    })

    try {
      await mockSwitchableCameras(page, 'first-abort')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      await expectVideoPlaying(page.getByTestId('video-self'))
      await expect(page.getByTestId('video-self')).toHaveCSS(
        'transform',
        'matrix(-1, 0, 0, 1, 0, 0)'
      )
      await openMobileActions(page)
      const publishRequestsBeforeSwitch = publishRequests.length
      await page.getByTestId('mobile-switch-camera').click()

      await expect
        .poll(() =>
          page.evaluate(() => {
            const state = (
              window as unknown as Window & {
                __cameraSwitchTest: {
                  backAttempts: number
                  oldTrackReadyStateOnFirstBack: string
                  oldTrackReadyStateOnRetry: string
                }
              }
            ).__cameraSwitchTest
            return [
              state.backAttempts,
              state.oldTrackReadyStateOnFirstBack,
              state.oldTrackReadyStateOnRetry,
            ]
          })
        )
        .toEqual([2, 'live', 'ended'])
      await expectVideoPlaying(page.getByTestId('video-self'))
      await expect(page.getByTestId('video-self')).toHaveCSS(
        'transform',
        'none'
      )

      const switchState = await page.evaluate(() => {
        const state = (
          window as unknown as Window & {
            __cameraSwitchTest: {
              activeCameraTrack?: MediaStreamTrack
              audioTrack?: MediaStreamTrack
              trackReplacements: string[]
              videoReplacementSettings: {
                deviceId?: string
                facingMode?: string
              }[]
            }
          }
        ).__cameraSwitchTest
        return {
          facingMode: state.activeCameraTrack?.getSettings().facingMode,
          audioState: state.audioTrack?.readyState,
          audioReplacements: state.trackReplacements.filter(
            kind => kind === 'audio'
          ).length,
          publishedVideo: state.videoReplacementSettings.at(-1),
        }
      })
      expect(switchState).toEqual({
        facingMode: 'environment',
        audioState: 'live',
        audioReplacements: 0,
        publishedVideo: { deviceId: 'camera-back', facingMode: 'environment' },
      })
      expect(publishRequests).toHaveLength(publishRequestsBeforeSwitch)

      const publishRequestsBeforeSecondSwitch = publishRequests.length
      await page.getByTestId('mobile-switch-camera').click()
      await expect
        .poll(() =>
          page.evaluate(() => {
            const state = (
              window as unknown as Window & {
                __cameraSwitchTest: {
                  activeCameraTrack?: MediaStreamTrack
                  videoReplacementSettings: {
                    deviceId?: string
                    facingMode?: string
                  }[]
                }
              }
            ).__cameraSwitchTest
            return {
              facingMode: state.activeCameraTrack?.getSettings().facingMode,
              publishedVideo: state.videoReplacementSettings.at(-1),
            }
          })
        )
        .toEqual({
          facingMode: 'user',
          publishedVideo: { deviceId: 'camera-front', facingMode: 'user' },
        })
      await expect(page.getByTestId('video-self')).toHaveCSS(
        'transform',
        'matrix(-1, 0, 0, 1, 0, 0)'
      )
      expect(publishRequests).toHaveLength(publishRequestsBeforeSecondSwitch)
    } finally {
      await context.close()
    }
  })

  test('uses device labels when facing mode settings are missing', async ({
    browser,
  }) => {
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    try {
      await mockSwitchableCameras(page, 'missing-facing-mode')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      const video = page.getByTestId('video-self')
      const mirrored = 'matrix(-1, 0, 0, 1, 0, 0)'
      await expectVideoPlaying(video)
      await expect(video).toHaveCSS('transform', mirrored)
      await openMobileActions(page)
      const switchButton = page.getByTestId('mobile-switch-camera')
      const activeDeviceId = () =>
        page.evaluate(() => {
          const state = (
            window as unknown as Window & {
              __cameraSwitchTest: {
                activeCameraTrack?: MediaStreamTrack
              }
            }
          ).__cameraSwitchTest
          return state.activeCameraTrack?.getSettings().deviceId
        })

      await switchButton.click()
      await expect.poll(activeDeviceId).toBe('camera-back')
      await expectVideoPlaying(video)
      await expect(video).toHaveCSS('transform', 'none')

      await switchButton.click()
      await expect.poll(activeDeviceId).toBe('camera-front')
      await expectVideoPlaying(video)
      await expect(video).toHaveCSS('transform', mirrored)
    } finally {
      await context.close()
    }
  })

  test('releases the camera retained by virtual background before retrying', async ({
    browser,
  }) => {
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    try {
      await mockSwitchableCameras(page, 'first-abort')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      await expectVideoPlaying(page.getByTestId('video-self'))
      await openMobileActions(page)
      const background = page.getByTestId('mobile-toggle-background')
      await background.click()
      await expect(background).toHaveAttribute('data-active', 'true', {
        timeout: 30_000,
      })
      await expectVideoPlaying(page.getByTestId('video-self'))

      await page.getByTestId('mobile-switch-camera').click()
      await expect
        .poll(() =>
          page.evaluate(() => {
            const state = (
              window as unknown as Window & {
                __cameraSwitchTest: {
                  backAttempts: number
                  oldTrackReadyStateOnFirstBack: string
                  oldTrackReadyStateOnRetry: string
                }
              }
            ).__cameraSwitchTest
            return [
              state.backAttempts,
              state.oldTrackReadyStateOnFirstBack,
              state.oldTrackReadyStateOnRetry,
            ]
          })
        )
        .toEqual([2, 'live', 'ended'])
      await expect(background).toHaveAttribute('data-active', 'true')
      await expectVideoPlaying(page.getByTestId('video-self'))
      await expect(page.getByTestId('video-self')).toHaveCSS(
        'transform',
        'none'
      )
      await background.click()
      await expect(background).toHaveAttribute('data-active', 'false')
      await expectVideoPlaying(page.getByTestId('video-self'))
      await expect(page.getByTestId('video-self')).toHaveCSS(
        'transform',
        'none'
      )
    } finally {
      await context.close()
    }
  })

  test('restores the previous camera after the released-source retry fails', async ({
    browser,
  }) => {
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    try {
      await mockSwitchableCameras(page, 'target-unavailable')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      await expectVideoPlaying(page.getByTestId('video-self'))
      await openMobileActions(page)
      await page.getByTestId('mobile-switch-camera').click()

      await expect(page.getByTestId('device-error')).toBeVisible()
      await expectVideoPlaying(page.getByTestId('video-self'))
      await expect(page.getByTestId('video-select')).toHaveValue('camera-front')
      await expect(page.getByTestId('toggle-video')).toHaveAttribute(
        'data-active',
        'true'
      )
    } finally {
      await context.close()
    }
  })

  test('turns video off when both the switch and camera restoration fail', async ({
    browser,
  }) => {
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    try {
      await mockSwitchableCameras(page, 'restore-fails')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      await expectVideoPlaying(page.getByTestId('video-self'))
      await openMobileActions(page)
      await page.getByTestId('mobile-switch-camera').click()

      await expect(page.getByTestId('device-error')).toBeVisible()
      const sheetBox = await page.getByTestId('more-menu').boundingBox()
      const mobileToastBox = await page
        .getByTestId('device-error')
        .boundingBox()
      expect(sheetBox).not.toBeNull()
      expect(mobileToastBox).not.toBeNull()
      expect(
        (mobileToastBox?.y ?? 0) + (mobileToastBox?.height ?? 0)
      ).toBeLessThan(sheetBox?.y ?? 0)
      await page.getByTestId('device-error-dismiss').click()
      await expect(page.getByTestId('device-error')).toHaveCount(0)
      await expect(page.getByTestId('more-menu')).toBeVisible()
      await expect(page.getByTestId('toggle-video')).toHaveAttribute(
        'data-active',
        'false'
      )
    } finally {
      await context.close()
    }
  })

  test('uses facing mode when explicit camera selection is unsupported', async ({
    browser,
  }) => {
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    try {
      await mockSwitchableCameras(page, 'unsupported-device-id')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      await openMobileActions(page)
      await page.getByTestId('mobile-switch-camera').click()

      await expectVideoPlaying(page.getByTestId('video-self'))
      const attempts = await page.evaluate(() => {
        const state = (
          window as unknown as Window & {
            __cameraSwitchTest: {
              backDeviceIdAttempts: number
              backFacingModeAttempts: number
              oldTrackReadyStateOnFirstBack: string
            }
          }
        ).__cameraSwitchTest
        return {
          deviceId: state.backDeviceIdAttempts,
          facingMode: state.backFacingModeAttempts,
          oldTrackState: state.oldTrackReadyStateOnFirstBack,
        }
      })
      expect(attempts).toEqual({
        deviceId: 1,
        facingMode: 1,
        oldTrackState: 'live',
      })
    } finally {
      await context.close()
    }
  })

  test('reports an unchanged camera when facing mode is ignored', async ({
    browser,
  }) => {
    const logs: Array<{ event: string; data?: Record<string, unknown> }> = []
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const mobilePage = await context.newPage()
    try {
      mobilePage.on('request', request => {
        if (
          request.method() !== 'POST' ||
          new URL(request.url()).pathname !== '/log'
        )
          return
        const entries = request.postDataJSON()?.logs as typeof logs | undefined
        logs.push(
          ...(entries ?? []).filter(
            entry => entry.event === 'camera_switch_result'
          )
        )
      })
      await mockSwitchableCameras(mobilePage, 'ignored-facing-mode')
      await createMeeting(mobilePage)
      await joinRoom(mobilePage, 'Alice')
      await expectVideoPlaying(mobilePage.getByTestId('video-self'))
      await openMobileActions(mobilePage)
      const switchButton = mobilePage.getByTestId('mobile-switch-camera')
      await switchButton.click()
      await expect(switchButton).toBeDisabled()
      await expect(switchButton).toBeEnabled()
      await mobilePage.evaluate(() =>
        window.dispatchEvent(new Event('beforeunload'))
      )

      await expect.poll(() => logs.length).toBe(1)
      expect(logs[0].data).toMatchObject({
        status: 'unchanged',
        switchConfirmed: false,
      })
    } finally {
      await context.close()
    }
  })

  test('keeps the current camera active after a permission failure', async ({
    browser,
  }) => {
    const logs: Array<{ event: string; data?: Record<string, unknown> }> = []
    const context = await browser.newContext({ ...devices['Pixel 7'] })
    const page = await context.newPage()
    try {
      page.on('request', request => {
        if (
          request.method() !== 'POST' ||
          new URL(request.url()).pathname !== '/log'
        )
          return
        const entries = request.postDataJSON()?.logs as typeof logs | undefined
        logs.push(
          ...(entries ?? []).filter(
            entry => entry.event === 'camera_switch_result'
          )
        )
      })
      await mockSwitchableCameras(page, 'permission-denied')
      await createMeeting(page)
      await joinRoom(page, 'Alice')
      await openMobileActions(page)
      await page.getByTestId('mobile-switch-camera').click()

      await expect(page.getByTestId('device-error')).toBeVisible()
      await expectVideoPlaying(page.getByTestId('video-self'))
      const state = await page.evaluate(() => {
        const camera = (
          window as unknown as Window & {
            __cameraSwitchTest: {
              backAttempts: number
              oldTrackReadyStateOnFirstBack: string
              activeCameraTrack?: MediaStreamTrack
            }
          }
        ).__cameraSwitchTest
        return {
          attempts: camera.backAttempts,
          previousTrackState: camera.oldTrackReadyStateOnFirstBack,
          currentTrackState: camera.activeCameraTrack?.readyState,
        }
      })
      expect(state).toEqual({
        attempts: 1,
        previousTrackState: 'live',
        currentTrackState: 'live',
      })
      await expect(page.getByTestId('toggle-video')).toHaveAttribute(
        'data-active',
        'true'
      )
      await expect.poll(() => logs.length).toBe(1)
      expect(logs[0].data).toMatchObject({
        diagnosis: 'camera_permission_or_policy_denied',
        suggestedAction: 'check_camera_permission_and_browser_site_settings',
      })
    } finally {
      await context.close()
    }
  })

  test('stops every temporary device probe track', async ({ page }) => {
    await page.addInitScript(() => {
      const getUserMedia = navigator.mediaDevices.getUserMedia.bind(
        navigator.mediaDevices
      )
      const probeTracks: MediaStreamTrack[] = []
      Object.assign(window, { __probeTracks: probeTracks })
      navigator.mediaDevices.getUserMedia = async constraints => {
        const stream = await getUserMedia(constraints)
        if (constraints?.audio === true && constraints?.video === true) {
          probeTracks.push(...stream.getTracks())
        }
        return stream
      }
    })

    await createMeeting(page)
    await expect(page.getByTestId('join-room')).toBeVisible()
    await expect
      .poll(() =>
        page.evaluate(() => {
          const tracks = (
            window as unknown as Window & { __probeTracks: MediaStreamTrack[] }
          ).__probeTracks
          return (
            tracks.length > 0 &&
            tracks.every(track => track.readyState === 'ended')
          )
        })
      )
      .toBe(true)
  })

  test('permission rejection restores device loading state', async ({
    page,
  }) => {
    await page.addInitScript(() => {
      navigator.mediaDevices.getUserMedia = async () => {
        throw new DOMException('Permission denied', 'NotAllowedError')
      }
      navigator.mediaDevices.enumerateDevices = async () =>
        [
          {
            deviceId: 'camera-under-test',
            kind: 'videoinput',
            label: 'Camera under test',
            groupId: 'test',
            toJSON() {
              return this
            },
          },
        ] as MediaDeviceInfo[]
    })

    await createMeeting(page)
    const selector = page.getByTestId('video-select')
    await expect(selector).toBeVisible()
    await selector.selectOption('camera-under-test')
    await expect(page.getByTestId('device-error')).toBeVisible()
    await expect(selector).toBeEnabled()
    await expect(page.getByTestId('toggle-video')).toBeEnabled()
    await page.getByTestId('device-error-dismiss').click()
    await expect(page.getByTestId('device-error')).toHaveCount(0)

    await joinRoom(page, 'Alice')
    const controlsBefore = await page
      .getByTestId('meeting-controls')
      .boundingBox()
    await selector.selectOption('camera-under-test')
    await expect(page.getByTestId('device-error')).toBeVisible()
    expect(await page.getByTestId('meeting-controls').boundingBox()).toEqual(
      controlsBefore
    )
    const toastBox = await page.getByTestId('device-error').boundingBox()
    expect(toastBox).not.toBeNull()
    expect(toastBox?.y ?? 0).toBeLessThan(controlsBefore?.y ?? 0)
    await page.getByTestId('device-error-dismiss').click()
    await expect(page.getByTestId('device-error')).toHaveCount(0)
  })

  test('hang up invalidates a delayed publish start', async ({ page }) => {
    const publishRequests: string[] = []
    page.on('request', request => {
      if (new URL(request.url()).pathname.startsWith('/whip/'))
        publishRequests.push(request.url())
    })
    await page.addInitScript(() => {
      const getUserMedia = navigator.mediaDevices.getUserMedia.bind(
        navigator.mediaDevices
      )
      navigator.mediaDevices.getUserMedia = constraints =>
        new Promise((resolve, reject) => {
          setTimeout(
            () => getUserMedia(constraints).then(resolve, reject),
            4000
          )
        })
    })

    await createMeeting(page)
    await page.getByTestId('name-input').fill('Alice')
    await page.getByTestId('join-room').click()
    await expect(page.getByTestId('hang-up')).toBeVisible()
    await page.getByTestId('hang-up').click()
    await page.getByTestId('leave-meeting').click()
    await expect(page.getByTestId('join-room')).toBeVisible()
    await page.waitForTimeout(11_000)
    expect(publishRequests).toHaveLength(0)
  })

  test('native display track ending stops sharing', async ({ page }) => {
    await mockDisplayMedia(page)
    await createMeeting(page)
    await joinRoom(page, 'Alice')

    const toggle = page.getByTestId('toggle-screen')
    await toggle.click()
    await expect(toggle).toHaveAttribute('data-active', 'true')
    await expect(toggle).toBeEnabled()
    await page.evaluate(() => {
      const stream = (
        window as unknown as Window & { __displayStream: MediaStream }
      ).__displayStream
      const track = stream.getVideoTracks()[0]
      track.stop()
      track.dispatchEvent(new Event('ended'))
    })
    await expect(toggle).toHaveAttribute('data-active', 'false')
    await expect(page.getByTestId('presentation-player')).toHaveCount(0)
    await expectVideoPlaying(page.getByTestId('video-self'))
  })

  test('presenter revocation stops an active share', async ({ browser }) => {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    try {
      await mockDisplayMedia(alice)
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      await expectVideoPlaying(alice.getByTestId('video-self'))
      const toggle = alice.getByTestId('toggle-screen')
      await toggle.click()
      await expect(toggle).toHaveAttribute('data-active', 'true')
      const bobId = await bob.evaluate(() => localStorage.getItem('stream'))
      const response = await alice.request.patch(`/room/${roomId}`, {
        headers: { Authorization: `Bearer ${await getApiToken(alice)}` },
        data: { presenter: bobId },
      })
      expect(response.ok()).toBe(true)
      await expect(toggle).toHaveAttribute('data-active', 'false')
      await expectVideoPlaying(alice.getByTestId('video-self'))
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  test('presenter revocation also cancels a pending share', async ({
    browser,
  }) => {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    try {
      await mockDisplayMedia(alice, 1000)
      await holdFirstCamera(alice)
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await expect
        .poll(() =>
          alice.evaluate(
            () =>
              (window as unknown as Window & { __cameraRequestCount: number })
                .__cameraRequestCount
          )
        )
        .toBe(1)
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      const presenceAfterRevoke: Array<{ screen: boolean }> = []
      let revoking = false
      alice.on('request', request => {
        if (
          revoking &&
          request.method() === 'PATCH' &&
          new URL(request.url()).pathname === `/room/${roomId}/presence`
        ) {
          presenceAfterRevoke.push(
            request.postDataJSON() as { screen: boolean }
          )
        }
      })
      const toggle = alice.getByTestId('toggle-screen')
      await toggle.click()
      const bobId = await bob.evaluate(() => localStorage.getItem('stream'))
      revoking = true
      const response = await alice.request.patch(`/room/${roomId}`, {
        headers: { Authorization: `Bearer ${await getApiToken(alice)}` },
        data: { presenter: bobId },
      })
      expect(response.ok()).toBe(true)
      await alice.evaluate(() => {
        const testWindow = window as unknown as Window & {
          __releaseCamera: () => void
        }
        testWindow.__releaseCamera()
      })
      await expect
        .poll(() =>
          alice.evaluate(() => {
            const stream = (
              window as unknown as Window & { __displayStream?: MediaStream }
            ).__displayStream
            return stream?.getVideoTracks()[0]?.readyState
          })
        )
        .toBe('ended')
      await expect(toggle).toHaveAttribute('data-active', 'false')
      await expectVideoPlaying(alice.getByTestId('video-self'))
      expect(presenceAfterRevoke.every(status => !status.screen)).toBe(true)
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  test('changing screen resolution keeps sharing active', async ({ page }) => {
    await mockDisplayMedia(page)
    await createMeeting(page)
    await joinRoom(page, 'Alice')

    const toggle = page.getByTestId('toggle-screen')
    await toggle.click()
    await expect(toggle).toHaveAttribute('data-active', 'true')
    await page.getByTestId('screen-resolution').selectOption('1080')
    await expect(toggle).toHaveAttribute('data-active', 'true')
    await expect(toggle).toBeEnabled()
  })

  test('camera and screen share keep independent states', async ({
    browser,
  }) => {
    test.setTimeout(120_000)
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    const publishPaths: string[] = []
    alice.on('request', request => {
      const path = new URL(request.url()).pathname
      if (request.method() === 'POST' && path.startsWith('/whip/')) {
        publishPaths.push(path)
      }
    })
    try {
      await mockDisplayMedia(alice)
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      const primaryStreamId = await getStreamId(alice)
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      const aliceCamera = alice
        .getByTestId('video-grid')
        .getByTestId('video-self')
      const bobCamera = bob
        .locator(
          `[data-testid="video-tile"][data-stream-id="${primaryStreamId}"]`
        )
        .getByTestId('video-remote')
      const cameraToggle = alice.getByTestId('toggle-video')
      const screenToggle = alice.getByTestId('toggle-screen')
      const alicePresentation = alice
        .getByTestId('presentation-player')
        .getByTestId('video-remote')
      const bobPresentation = bob
        .getByTestId('presentation-player')
        .getByTestId('video-remote')
      await Promise.all([
        expectVideoPlaying(aliceCamera),
        expectVideoPlaying(bobCamera),
      ])

      await cameraToggle.click()
      await expect(cameraToggle).toHaveAttribute('data-active', 'false')
      await expect(aliceCamera).toBeHidden()
      await expect(bobCamera).toBeHidden()

      await screenToggle.click()
      await expect(screenToggle).toHaveAttribute('data-active', 'true')
      await Promise.all([
        expectVideoPlaying(alicePresentation),
        expectVideoPlaying(bobPresentation),
      ])
      expect(publishPaths).toContain(`/whip/${primaryStreamId}`)
      expect(publishPaths).toContain(`/whip/${primaryStreamId}-screen`)
      await expect(cameraToggle).toHaveAttribute('data-active', 'false')
      await expect(aliceCamera).toBeHidden()
      await expect(bobCamera).toBeHidden()

      await screenToggle.click()
      await expect(screenToggle).toHaveAttribute('data-active', 'false')
      await expect(alice.getByTestId('presentation-player')).toHaveCount(0)
      await expect(bob.getByTestId('presentation-player')).toHaveCount(0)
      await expect(cameraToggle).toHaveAttribute('data-active', 'false')
      await expect(aliceCamera).toBeHidden()
      await expect(bobCamera).toBeHidden()

      await cameraToggle.click()
      await expect(cameraToggle).toHaveAttribute('data-active', 'true')
      await Promise.all([
        expectVideoPlaying(aliceCamera),
        expectVideoPlaying(bobCamera),
      ])
      await screenToggle.click()
      await expect(screenToggle).toHaveAttribute('data-active', 'true')
      await Promise.all([
        expectVideoPlaying(alicePresentation),
        expectVideoPlaying(bobPresentation),
        expectVideoPlaying(aliceCamera),
        expectVideoPlaying(bobCamera),
      ])

      await cameraToggle.click()
      await expect(cameraToggle).toHaveAttribute('data-active', 'false')
      await expect(aliceCamera).toBeHidden()
      await expect(bobCamera).toBeHidden()
      await Promise.all([
        expectVideoPlaying(alicePresentation),
        expectVideoPlaying(bobPresentation),
      ])

      await cameraToggle.click()
      await expect(cameraToggle).toHaveAttribute('data-active', 'true')
      await Promise.all([
        expectVideoPlaying(alicePresentation),
        expectVideoPlaying(bobPresentation),
        expectVideoPlaying(aliceCamera),
        expectVideoPlaying(bobCamera),
      ])
      await screenToggle.click()
      await expect(screenToggle).toHaveAttribute('data-active', 'false')
      await expect(cameraToggle).toHaveAttribute('data-active', 'true')
      await Promise.all([
        expectVideoPlaying(aliceCamera),
        expectVideoPlaying(bobCamera),
      ])
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  test('camera playback continues on both sides during repeated screen shares', async ({
    browser,
  }) => {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    const aspectRatio = (video: Locator) =>
      video.evaluate((el: HTMLVideoElement) => el.videoWidth / el.videoHeight)
    const expectSourcePlaying = async (video: Locator, ratio: number) => {
      await expect.poll(() => aspectRatio(video)).toBeCloseTo(ratio, 1)
      await expectVideoPlaying(video)
    }

    try {
      // Give the screen and camera distinct shapes so lingering frames from
      // the previous source cannot satisfy a playback assertion.
      await alice.addInitScript(() => {
        navigator.mediaDevices.getDisplayMedia = async () => {
          const canvas = document.createElement('canvas')
          canvas.width = 640
          canvas.height = 360
          const context = canvas.getContext('2d')
          if (!context) throw new Error('Missing canvas context')
          const stream = canvas.captureStream(20)
          const [track] = stream.getVideoTracks()
          let position = 0
          const interval = setInterval(() => {
            if (track.readyState === 'ended') {
              clearInterval(interval)
              return
            }
            context.clearRect(0, 0, canvas.width, canvas.height)
            context.fillRect(position, 0, 80, canvas.height)
            position = (position + 8) % canvas.width
          }, 50)
          return stream
        }
      })
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      const aliceCamera = alice
        .getByTestId('video-grid')
        .getByTestId('video-self')
      const bobCamera = bob
        .getByTestId('video-grid')
        .getByTestId('video-remote')
      await Promise.all([
        expectVideoPlaying(aliceCamera),
        expectVideoPlaying(bobCamera),
      ])
      const cameraRatio = await aspectRatio(aliceCamera)
      const screenRatio = 16 / 9
      expect(cameraRatio).not.toBeCloseTo(screenRatio, 1)

      const toggle = alice.getByTestId('toggle-screen')
      const alicePresentation = alice.getByTestId('presentation-player')
      const bobPresentation = bob.getByTestId('presentation-player')
      for (let share = 0; share < 2; share++) {
        await toggle.click()
        await Promise.all([
          expectSourcePlaying(
            alicePresentation.getByTestId('video-remote'),
            screenRatio
          ),
          expectSourcePlaying(
            bobPresentation.getByTestId('video-remote'),
            screenRatio
          ),
          expectSourcePlaying(aliceCamera, cameraRatio),
          expectSourcePlaying(bobCamera, cameraRatio),
        ])

        await toggle.click()
        await Promise.all([
          expect(alicePresentation).toHaveCount(0),
          expect(bobPresentation).toHaveCount(0),
        ])
        await Promise.all([
          expectSourcePlaying(aliceCamera, cameraRatio),
          expectSourcePlaying(bobCamera, cameraRatio),
        ])
      }
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  // https://github.com/binbat/woom/issues/47
  // A stops sharing while B is still sharing must not lose B's presentation:
  // the slot is derived from everyone currently sharing, not last-writer-wins.
  test('stopping the second share keeps the first presentation', async ({
    browser,
  }) => {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    try {
      await mockDisplayMedia(alice)
      await mockDisplayMedia(bob)
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')

      const alicePresentation = alice
        .getByTestId('presentation-player')
        .getByTestId('video-remote')
      const bobPresentation = bob
        .getByTestId('presentation-player')
        .getByTestId('video-remote')

      const aliceToggle = alice.getByTestId('toggle-screen')
      await aliceToggle.click()
      await expect(aliceToggle).toHaveAttribute('data-active', 'true')
      await expectVideoPlaying(alicePresentation)
      await expectVideoPlaying(bobPresentation)

      const bobToggle = bob.getByTestId('toggle-screen')
      await bobToggle.click()
      await expect(bobToggle).toHaveAttribute('data-active', 'true')
      await expectVideoPlaying(alicePresentation)
      await expectVideoPlaying(bobPresentation)

      await bobToggle.click()
      await expect(bobToggle).toHaveAttribute('data-active', 'false')
      await expect(aliceToggle).toHaveAttribute('data-active', 'true')
      await expectVideoPlaying(alicePresentation)
      await expectVideoPlaying(bobPresentation)
    } finally {
      await aliceContext.close()
      await bobContext.close()
    }
  })

  // The stage must be a deterministic function of share start order: the
  // newest share takes it on every client, including late joiners whose SSE
  // snapshot arrives in arbitrary stream order.
  test('newest share takes the stage for present and late-joining viewers', async ({
    browser,
  }) => {
    const aliceContext = await browser.newContext()
    const bobContext = await browser.newContext()
    const carolContext = await browser.newContext()
    const alice = await aliceContext.newPage()
    const bob = await bobContext.newPage()
    const carol = await carolContext.newPage()
    try {
      await mockDisplayMedia(alice)
      await mockDisplayMedia(bob)
      const roomId = await createMeeting(alice)
      await joinRoom(alice, 'Alice')
      await joinMeetingFromWelcome(bob, roomId)
      await joinRoom(bob, 'Bob')
      const aliceScreen = `${await getStreamId(alice)}-screen`
      const bobScreen = `${await getStreamId(bob)}-screen`
      const aliceStage = alice.getByTestId('presentation-player')
      const bobStage = bob.getByTestId('presentation-player')
      const carolStage = carol.getByTestId('presentation-player')

      await alice.getByTestId('toggle-screen').click()
      await expect(aliceStage).toHaveAttribute('data-stream-id', aliceScreen)
      await expect(bobStage).toHaveAttribute('data-stream-id', aliceScreen)

      await bob.getByTestId('toggle-screen').click()
      await expect(aliceStage).toHaveAttribute('data-stream-id', bobScreen)
      await expect(bobStage).toHaveAttribute('data-stream-id', bobScreen)

      await joinMeetingFromWelcome(carol, roomId)
      await joinRoom(carol, 'Carol')
      await expect(carolStage).toHaveAttribute('data-stream-id', bobScreen)

      await bob.getByTestId('toggle-screen').click()
      await expect(aliceStage).toHaveAttribute('data-stream-id', aliceScreen)
      await expect(bobStage).toHaveAttribute('data-stream-id', aliceScreen)
      await expect(carolStage).toHaveAttribute('data-stream-id', aliceScreen)
    } finally {
      await aliceContext.close()
      await bobContext.close()
      await carolContext.close()
    }
  })
})
