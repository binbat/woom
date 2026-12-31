import { onScopeDispose, type ShallowRef, shallowRef } from 'vue'
import { WHIPClient } from 'whip-whep/whip'
import { type Stream, StreamState, token } from '../../lib/api'
import type { VirtualBackgroundId } from '../../lib/background'
import {
  asyncGetAudioStream,
  asyncGetVideoStream,
  deviceNone,
  deviceScreen,
  deviceSegmenter,
} from '../../lib/device'
import { log } from '../../lib/log'
import {
  enableOpusVbrAndDtx,
  preferPublishCodecs,
  sampleRtp,
  videoOfferDiagnostics,
} from '../../lib/rtp'
import { hasWebRtc } from '../../lib/util'
import { setting } from '../../store/setting'
import { VirtualBackgroundStream } from './imageSegmentation'
import { Context, type Data, event } from './whxp'

interface WHIPData extends Data {
  setStreamId: (id: string) => void
  setUserName: (name: string) => void
  setUserAvatar: (avatar: string) => void
  setSyncUserStatus: (callback: (userStatus: Stream) => void) => void

  currentDeviceAudio: string
  currentDeviceVideo: string
  cameraFacingMode: CameraFacingMode | undefined
  virtualBackgroundEnabled: boolean
  videoUnavailable: boolean
  mediaNegotiationFailed: boolean
  setCurrentDeviceAudio: (current: string) => Promise<void>
  setCurrentDeviceVideo: (
    current: string,
    constraints?: MediaTrackConstraints
  ) => Promise<void>
  switchCamera: () => Promise<void>
  toggleEnableAudio: () => Promise<void>
  toggleEnableVideo: () => Promise<void>
  stopScreenSharing: () => Promise<void>
  revokeScreenSharing: () => Promise<void>

  setVirtualBackground: (id: VirtualBackgroundId) => Promise<void>
  toggleEnableVirtualBackground: () => Promise<void>
}

type PublishMode = 'preferred' | 'baseline' | 'audio-only'
type PublishStage =
  | 'configure'
  | 'createOffer'
  | 'whip_request'
  | 'whip_response_processing'
  | 'setLocalDescription'
  | 'setRemoteDescription'

interface PublishSession {
  generation: number
  mode: PublishMode
  client: WHIPClient
  pc: RTCPeerConnection
  onStateChange: () => void
  aborted: boolean
  abort: () => void
  abortedPromise: Promise<never>
  publish?: Promise<void>
  cleanup?: Promise<void>
  disconnectTimer?: number
  rtpLogged?: boolean
  checking?: boolean
}

const stopTracks = (stream: MediaStream, kind?: 'audio' | 'video') => {
  const tracks =
    kind === 'audio'
      ? stream.getAudioTracks()
      : kind === 'video'
        ? stream.getVideoTracks()
        : stream.getTracks()
  tracks.forEach(track => {
    track.stop()
  })
}

type CameraFacingMode = 'user' | 'environment'

function oppositeFacingMode(mode: CameraFacingMode): CameraFacingMode {
  return mode === 'user' ? 'environment' : 'user'
}

function facingModeFromLabel(label: string): CameraFacingMode | undefined {
  const normalized = label.toLowerCase()
  if (/\b(front|user|selfie)\b/.test(normalized)) return 'user'
  if (/\b(back|rear|environment)\b/.test(normalized)) return 'environment'
  return undefined
}

function isResourceError(error: unknown) {
  return (
    (error instanceof DOMException &&
      ['AbortError', 'NotReadableError'].includes(error.name)) ||
    (error instanceof Error &&
      ['AbortError', 'NotReadableError'].includes(error.name))
  )
}

function isConstraintError(error: unknown) {
  return (
    (error instanceof DOMException &&
      ['OverconstrainedError', 'NotFoundError'].includes(error.name)) ||
    (error instanceof Error &&
      ['OverconstrainedError', 'NotFoundError'].includes(error.name))
  )
}

function cameraErrorDiagnostics(error: unknown) {
  const errorName =
    error instanceof Error && /^[A-Za-z]{1,40}$/.test(error.name)
      ? error.name
      : 'Error'
  const constraint =
    error instanceof DOMException &&
    'constraint' in error &&
    typeof error.constraint === 'string'
      ? error.constraint
      : undefined
  if (errorName === 'NotAllowedError' || errorName === 'SecurityError') {
    return {
      errorName,
      constraint,
      diagnosis: 'camera_permission_or_policy_denied',
      suggestedAction: 'check_camera_permission_and_browser_site_settings',
    }
  }
  if (errorName === 'NotFoundError' || errorName === 'OverconstrainedError') {
    return {
      errorName,
      constraint,
      diagnosis: 'requested_camera_or_constraint_unavailable',
      suggestedAction: 'check_available_cameras_and_retry_facing_mode_fallback',
    }
  }
  if (errorName === 'NotReadableError' || errorName === 'AbortError') {
    return {
      errorName,
      constraint,
      diagnosis: 'camera_busy_or_source_start_failed',
      suggestedAction: 'close_other_camera_users_and_retry_camera_switch',
    }
  }
  return {
    errorName,
    constraint,
    diagnosis: 'camera_switch_failed_for_unclassified_reason',
    suggestedAction: 'check_browser_console_and_camera_permissions',
  }
}

class CameraSwitchSupersededError extends Error {
  constructor() {
    super('Camera switch superseded by a newer video request')
    this.name = 'CameraSwitchSupersededError'
  }
}

function cameraSwitchConfirmation(
  currentDeviceId: string,
  currentFacingMode: CameraFacingMode | undefined,
  targetFacingMode: CameraFacingMode,
  returnedDeviceId?: string,
  returnedFacingMode?: string
): 'succeeded' | 'unchanged' | 'mismatch' | 'unverified' {
  const facingModeKnown =
    returnedFacingMode === 'user' || returnedFacingMode === 'environment'
  const deviceChanged =
    !!returnedDeviceId && returnedDeviceId !== currentDeviceId
  if (returnedDeviceId && !deviceChanged) return 'unchanged'
  if (facingModeKnown && returnedFacingMode !== targetFacingMode)
    return deviceChanged ? 'mismatch' : 'unchanged'
  if (
    deviceChanged ||
    (facingModeKnown && returnedFacingMode === targetFacingMode)
  )
    return 'succeeded'
  if (
    returnedDeviceId === currentDeviceId ||
    currentFacingMode === targetFacingMode
  )
    return 'unchanged'
  return 'unverified'
}

export class WHIPContext extends Context {
  cache: WHIPData

  currentDeviceAudio = deviceNone.deviceId
  currentDeviceVideo = deviceNone.deviceId
  cameraFacingMode: CameraFacingMode | undefined = undefined
  currentVideoConstraints: MediaTrackConstraints | undefined = undefined
  virtualBackgroundEnabled = false
  segmentation: VirtualBackgroundStream | null = null

  private session: PublishSession | undefined
  private generation = 0
  private wantsRunning = false
  private videoMode: PublishMode = 'preferred'
  private lastPublishFailure:
    | { diagnosis: string; suggestedAction: string }
    | undefined
  private mediaNegotiationFailed = false
  private retiringSession: Promise<void> | undefined
  private startOperation:
    | { generation: number; promise: Promise<void> }
    | undefined
  private cancelTrackWait: (() => void) | undefined
  private audioGeneration = 0
  private videoGeneration = 0
  private pendingScreenGeneration: number | undefined
  private pendingVideoRequest:
    | {
        current: string
        constraints?: MediaTrackConstraints
        promise: Promise<void>
      }
    | undefined
  private normalVideoRequest: {
    current: string
    constraints?: MediaTrackConstraints
  } = { current: deviceNone.deviceId }
  private lastRequestedFacingMode: CameraFacingMode | undefined

  toggleEnableAudio = async () =>
    this.setCurrentDeviceAudio(
      this.userStatus.audioStartedAt > 0
        ? deviceNone.deviceId
        : this.currentDeviceAudio
    )
  toggleEnableVideo = async () =>
    this.setCurrentDeviceVideo(
      this.userStatus.videoStartedAt > 0
        ? deviceNone.deviceId
        : this.currentDeviceVideo
    )
  toggleEnableVirtualBackground = async () =>
    this.setCurrentDeviceVideo(
      this.virtualBackgroundEnabled
        ? this.currentDeviceVideo
        : deviceSegmenter.deviceId
    )
  setVirtualBackground = async (id: VirtualBackgroundId) => {
    const previous = setting.virtualBackground
    setting.virtualBackground = id
    try {
      if (this.virtualBackgroundEnabled && this.segmentation) {
        await this.segmentation.setBackground(id)
      } else if (
        this.userStatus.videoStartedAt > 0 &&
        !this.userStatus.screen
      ) {
        await this.setCurrentDeviceVideo(deviceSegmenter.deviceId)
      }
    } catch (error) {
      setting.virtualBackground = previous
      throw error
    }
  }
  stopScreenSharing = async () => {
    await this.updateVideo(
      this.normalVideoRequest.current,
      this.normalVideoRequest.constraints,
      true
    )
  }
  revokeScreenSharing = async () => {
    if (
      this.pendingScreenGeneration === this.videoGeneration ||
      this.userStatus.screen
    ) {
      await this.stopScreenSharing()
    }
  }

  constructor(id: string) {
    super(id)
    this.cache = this.clone()
  }

  syncUserStatus = (_: Stream) => {}
  setSyncUserStatus = (callback: (userStatus: Stream) => void) => {
    callback(this.userStatus)
    this.syncUserStatus = callback
  }

  setStreamId = (id: string) => {
    if (this.id === id) return
    this.id = id
    this.sync()
  }

  setUserName = (name: string) => {
    this.userStatus.name = name
    this.sync()
    this.syncUserStatus(this.userStatus)
  }

  setUserAvatar = (avatar: string) => {
    this.userStatus.avatar = avatar
    this.sync()
    this.syncUserStatus(this.userStatus)
  }

  clone(): WHIPData {
    return {
      id: this.id,
      stream: this.stream,
      userStatus: this.userStatus,
      stop: () => this.stop(),
      start: () => this.start(),
      restart: () => this.restart(),

      setStreamId: (id: string) => this.setStreamId(id),
      setUserName: (name: string) => this.setUserName(name),
      setUserAvatar: (avatar: string) => this.setUserAvatar(avatar),
      setSyncUserStatus: (callback: (userStatus: Stream) => void) =>
        this.setSyncUserStatus(callback),

      currentDeviceAudio: this.currentDeviceAudio,
      currentDeviceVideo: this.currentDeviceVideo,
      cameraFacingMode: this.cameraFacingMode,
      virtualBackgroundEnabled: this.virtualBackgroundEnabled,
      videoUnavailable: this.videoMode === 'audio-only',
      mediaNegotiationFailed: this.mediaNegotiationFailed,
      setCurrentDeviceAudio: (current: string) =>
        this.setCurrentDeviceAudio(current),
      setCurrentDeviceVideo: (
        current: string,
        constraints?: MediaTrackConstraints
      ) => this.setCurrentDeviceVideo(current, constraints),
      switchCamera: () => this.switchCamera(),
      toggleEnableAudio: () => this.toggleEnableAudio(),
      toggleEnableVideo: () => this.toggleEnableVideo(),
      stopScreenSharing: () => this.stopScreenSharing(),
      revokeScreenSharing: () => this.revokeScreenSharing(),

      setVirtualBackground: (id: VirtualBackgroundId) =>
        this.setVirtualBackground(id),
      toggleEnableVirtualBackground: () => this.toggleEnableVirtualBackground(),
    }
  }

  export = () => this.cache

  sync() {
    this.cache = this.clone()
    this.dispatchEvent(event)
  }

  private isRunningGeneration(generation: number) {
    return this.wantsRunning && generation === this.generation
  }

  private addPublishTracks(pc: RTCPeerConnection, mode: PublishMode) {
    const audioTracks = this.stream.getAudioTracks()
    if (audioTracks.length) {
      audioTracks.forEach(track => {
        pc.addTrack(track)
      })
    } else {
      pc.addTransceiver('audio', { direction: 'sendonly' })
    }
    if (mode === 'audio-only') return true
    this.stream.getVideoTracks().forEach(track => {
      pc.addTrack(track)
    })
    return preferPublishCodecs(pc, mode === 'baseline')
  }

  private createSession(generation: number, mode: PublishMode): PublishSession {
    const pc = new RTCPeerConnection()
    let rejectAborted: ((reason?: unknown) => void) | undefined
    const abortedPromise = new Promise<never>((_resolve, reject) => {
      rejectAborted = reject
    })
    // Prevent unhandled rejection when a session is retired before any wrapper awaits it.
    abortedPromise.catch(() => {})
    const session: PublishSession = {
      generation,
      mode,
      client: new WHIPClient(),
      pc,
      onStateChange: () => {},
      aborted: false,
      abort: () => {
        if (session.aborted) return
        session.aborted = true
        rejectAborted?.(new DOMException('Publish aborted', 'AbortError'))
      },
      abortedPromise,
    }
    session.onStateChange = () => {
      if (
        this.session !== session ||
        !this.isRunningGeneration(session.generation)
      )
        return
      if (session.disconnectTimer !== undefined) {
        window.clearTimeout(session.disconnectTimer)
        session.disconnectTimer = undefined
      }
      this.userStatus.state = pc.connectionState as StreamState
      if (
        this.userStatus.state === StreamState.Failed ||
        this.userStatus.state === StreamState.Disconnected
      ) {
        log('warn', 'whip_state', pc.connectionState, { id: this.id })
      }
      this.sync()
      this.syncUserStatus(this.userStatus)
      if (pc.connectionState === 'disconnected') {
        // The regular watchdog runs every five seconds. Give brief glitches
        // one second to heal, then rebuild once.
        session.disconnectTimer = window.setTimeout(() => {
          session.disconnectTimer = undefined
          if (
            this.session !== session ||
            !this.isRunningGeneration(session.generation) ||
            this.startOperation ||
            pc.connectionState !== 'disconnected'
          )
            return
          log('warn', 'whip_disconnect_restart', '', { id: this.id })
          void this.restart()
        }, 1_000)
      }
    }
    pc.addEventListener('connectionstatechange', session.onStateChange)
    return session
  }

  private cleanupSession(session: PublishSession): Promise<void> {
    if (session.cleanup) return session.cleanup
    session.cleanup = (async () => {
      const { client, pc } = session
      session.abort()
      if (session.disconnectTimer !== undefined) {
        window.clearTimeout(session.disconnectTimer)
        session.disconnectTimer = undefined
      }
      pc.removeEventListener('connectionstatechange', session.onStateChange)
      pc.onconnectionstatechange = null
      pc.onicecandidate = null
      pc.ontrack = null
      pc.close()
      try {
        if (session.publish) await session.publish.catch(() => {})
        await client.stop()
      } catch {
        // Signaling can fail before an upstream resource exists.
      } finally {
        pc.close()
      }
    })()
    return session.cleanup
  }

  private retireSession(session: PublishSession) {
    if (this.session === session) this.session = undefined
    const cleanup = this.cleanupSession(session)
    this.retiringSession = cleanup
    void cleanup.then(() => {
      if (this.retiringSession === cleanup) this.retiringSession = undefined
    })
    return cleanup
  }

  private async publishAttempt(generation: number, mode: PublishMode) {
    const session = this.createSession(generation, mode)
    this.session = session
    const { pc, client } = session
    const phase: { value: PublishStage | undefined } = { value: 'configure' }
    let offerSdp: string | undefined
    let published = false
    try {
      if (!this.addPublishTracks(pc, mode)) {
        this.lastPublishFailure = {
          diagnosis: 'no_mutual_h264_baseline',
          suggestedAction:
            'check_browser_h264_capabilities_or_continue_audio_only',
        }
        log('warn', 'whip_codec_fallback', '', {
          id: this.id,
          mode,
          diagnosis: this.lastPublishFailure.diagnosis,
          suggestedAction: this.lastPublishFailure.suggestedAction,
          ...videoOfferDiagnostics(),
        })
        return false
      }
      // whip-whep applies the offer after the POST provides ICE servers. Mark
      // failures at the browser API call so signaling errors can still retry.
      // Chromium can leave createOffer/SDP promises pending forever if pc.close()
      // runs while they are in flight; racing with session.abortedPromise keeps
      // retireSession() from deadlocking when a video track triggers restart().
      const raceWithAbort = <T>(promise: Promise<T>): Promise<T> => {
        if (session.aborted) {
          promise.catch(() => {})
          return Promise.reject(
            new DOMException('Publish aborted', 'AbortError')
          )
        }
        promise.catch(() => {})
        return Promise.race([promise, session.abortedPromise])
      }
      const createOffer = pc.createOffer.bind(pc)
      const setLocalDescription = pc.setLocalDescription.bind(pc)
      const setRemoteDescription = pc.setRemoteDescription.bind(pc)
      Object.assign(pc, {
        async createOffer(options?: RTCOfferOptions) {
          phase.value = 'createOffer'
          const offer = await raceWithAbort(createOffer(options))
          if (session.aborted) {
            throw new DOMException('Publish aborted', 'AbortError')
          }
          const sdp = enableOpusVbrAndDtx(offer.sdp ?? '')
          offerSdp = sdp
          phase.value = 'whip_request'
          return { ...offer, sdp }
        },
        async setLocalDescription(
          description?: RTCLocalSessionDescriptionInit
        ) {
          phase.value = 'setLocalDescription'
          await raceWithAbort(setLocalDescription(description))
          phase.value = 'whip_response_processing'
        },
        async setRemoteDescription(description: RTCSessionDescriptionInit) {
          phase.value = 'setRemoteDescription'
          await raceWithAbort(setRemoteDescription(description))
          phase.value = undefined
        },
      })
      this.userStatus.state = StreamState.Signaled
      this.sync()
      this.syncUserStatus(this.userStatus)
      session.publish = client.publish(
        pc,
        `${location.origin}/whip/${this.id}`,
        token
      )
      await session.publish
      published = true
      log('info', 'whip_publish_mode', '', {
        id: this.id,
        mode,
        videoAvailable: mode !== 'audio-only',
        fallbackUsed: mode !== 'preferred',
      })
      return true
    } catch (error) {
      if (!this.isRunningGeneration(generation)) return false
      const errorName = error instanceof Error ? error.name : ''
      const safeName = /^[A-Za-z]{1,40}$/.test(errorName) ? errorName : 'Error'
      const stage = phase.value
      const diagnosis =
        stage === 'setRemoteDescription'
          ? 'browser_rejected_server_sdp_answer'
          : stage === 'whip_request'
            ? 'whip_request_or_server_response_failed'
            : stage === 'whip_response_processing'
              ? 'whip_response_or_local_ice_processing_failed'
              : 'browser_rejected_local_sdp'
      const suggestedAction =
        stage === 'setRemoteDescription'
          ? 'compare_browser_codec_capabilities_with_live777_answer_and_server_logs'
          : stage === 'whip_request'
            ? 'check_network_proxy_and_live777_http_status_or_server_logs'
            : stage === 'whip_response_processing'
              ? 'check_whip_response_headers_and_browser_local_ice_parameters'
              : 'check_browser_codec_capabilities_and_local_sdp_diagnostics'
      this.lastPublishFailure = { diagnosis, suggestedAction }
      if (
        stage !== 'configure' &&
        stage !== 'createOffer' &&
        stage !== 'setLocalDescription'
      ) {
        const message = error instanceof Error ? error.message : ''
        const safeMessage =
          /^Request rejected with status [1-5]\d{2}$/.test(message) ||
          message === 'Response missing location header'
            ? message
            : ''
        log('error', 'whip_publish_failed', safeMessage, {
          id: this.id,
          mode,
          phase: stage ?? 'unknown',
          errorName: safeName,
          diagnosis,
          suggestedAction,
          ...videoOfferDiagnostics(offerSdp),
        })
        this.setFailedState()
        return true
      }
      log('error', 'whip_local_sdp_failed', '', {
        id: this.id,
        stage,
        mode,
        hasVideo: mode !== 'audio-only',
        errorName: safeName,
        diagnosis,
        suggestedAction,
        ...videoOfferDiagnostics(offerSdp),
      })
      return false
    } finally {
      if (this.session === session && !published)
        await this.retireSession(session)
    }
  }

  private async publishWithFallback(generation: number) {
    while (this.isRunningGeneration(generation)) {
      const mode = this.stream.getVideoTracks().length
        ? this.videoMode
        : 'audio-only'
      this.lastPublishFailure = undefined
      if (await this.publishAttempt(generation, mode)) return true
      if (!this.isRunningGeneration(generation)) return false
      if (mode === 'audio-only') {
        log('error', 'whip_negotiation_exhausted', '', {
          id: this.id,
          mode,
          ...(this.lastPublishFailure ?? {
            diagnosis: 'audio_only_negotiation_failed',
            suggestedAction: 'check_microphone_and_live777_signaling_logs',
          }),
        })
        this.mediaNegotiationFailed = true
        this.setFailedState()
        return false
      }
      if (mode === 'preferred') {
        this.videoMode = 'baseline'
        log('warn', 'whip_video_fallback', '', {
          id: this.id,
          fromMode: mode,
          toMode: 'baseline',
          ...(this.lastPublishFailure ?? {
            diagnosis: 'preferred_video_negotiation_failed',
            suggestedAction: 'check_browser_codec_capabilities_and_sdp_logs',
          }),
        })
      } else {
        this.videoMode = 'audio-only'
        log('warn', 'whip_video_fallback', '', {
          id: this.id,
          fromMode: mode,
          toMode: 'audio-only',
          ...(this.lastPublishFailure ?? {
            diagnosis: 'baseline_video_negotiation_failed',
            suggestedAction:
              'check_h264_baseline_support_or_continue_audio_only',
          }),
        })
        this.videoGeneration++
        this.pendingScreenGeneration = undefined
        this.disableVideo()
      }
    }
    return false
  }

  private async replaceTrack(
    kind: 'audio' | 'video',
    track: MediaStreamTrack | null
  ) {
    if (this.wantsRunning && this.mediaNegotiationFailed) {
      this.mediaNegotiationFailed = false
      await this.restart()
      return
    }
    const session = this.session
    if (!session || !this.isRunningGeneration(session.generation)) return
    if (kind === 'video' && track && session.mode === 'audio-only') {
      await this.restart()
      return
    }
    const transceiver = session.pc
      .getTransceivers()
      .find(item => item.receiver.track.kind === kind)
    if (transceiver) await transceiver.sender.replaceTrack(track)
  }

  async setCurrentDeviceAudio(current: string) {
    const generation = ++this.audioGeneration
    if (
      current === this.currentDeviceAudio &&
      this.userStatus.audioStartedAt > 0
    )
      return

    const mediaStream = await asyncGetAudioStream(current)
    if (generation !== this.audioGeneration) {
      stopTracks(mediaStream)
      return
    }

    const currentStream = this.stream
    const audioTracks = mediaStream.getAudioTracks()
    this.stream = new MediaStream([
      ...audioTracks,
      ...currentStream.getVideoTracks(),
    ])
    stopTracks(currentStream, 'audio')
    const audioOn = current !== deviceNone.deviceId
    this.userStatus.audioStartedAt = audioOn
      ? this.userStatus.audioStartedAt || Date.now()
      : 0
    if (current !== deviceNone.deviceId) this.currentDeviceAudio = current
    this.sync()
    this.syncUserStatus(this.userStatus)
    await this.replaceTrack('audio', audioTracks[0] || null)
    if (generation !== this.audioGeneration) return
  }

  private async updateVideo(
    current: string,
    constraints?: MediaTrackConstraints,
    force = false,
    preserveVirtualBackground = false,
    cameraAttempt?: {
      switchId: string
      attempt: number
      oldSourceReleased: boolean
      fallbackUsed: boolean
      selectedConstraintType: string
      requestedFacingMode: CameraFacingMode
      currentDeviceId: string
      candidateCount: number
    }
  ): Promise<boolean> {
    if (this.videoMode === 'audio-only') return false
    const generation = ++this.videoGeneration
    if (
      !cameraAttempt &&
      ![
        deviceNone.deviceId,
        deviceScreen.deviceId,
        deviceSegmenter.deviceId,
      ].includes(current) &&
      this.userStatus.videoStartedAt === 0
    ) {
      this.normalVideoRequest = { current, constraints }
    }
    this.pendingScreenGeneration =
      current === deviceScreen.deviceId ? generation : undefined
    if (
      !force &&
      current === this.currentDeviceVideo &&
      this.currentVideoConstraints === constraints &&
      this.userStatus.videoStartedAt > 0 &&
      !this.virtualBackgroundEnabled
    )
      return true

    const previousSegmentation = this.segmentation
    const previousCameraSettings =
      previousSegmentation &&
      current === this.currentDeviceVideo &&
      constraints === undefined
        ? previousSegmentation.getCameraSettings()
        : undefined
    let mediaStream: MediaStream
    let segmentation: VirtualBackgroundStream | null = null
    try {
      if (
        preserveVirtualBackground &&
        ![deviceNone.deviceId, deviceScreen.deviceId].includes(current)
      ) {
        const sourceStream = await asyncGetVideoStream(
          current,
          constraints,
          cameraAttempt
        )
        const sourceTrack = sourceStream.getVideoTracks()[0]
        if (!sourceTrack) {
          stopTracks(sourceStream)
          throw new Error('No video track available')
        }
        segmentation = new VirtualBackgroundStream(
          setting.virtualBackground,
          () => {
            if (
              generation !== this.videoGeneration ||
              this.segmentation !== segmentation
            )
              return
            void this.updateVideo(
              this.currentDeviceVideo,
              this.currentVideoConstraints
            ).catch(error => {
              log('error', 'virtual_background_recovery_failed', String(error))
            })
          }
        )
        try {
          mediaStream = await segmentation.startStream(sourceTrack)
        } finally {
          stopTracks(sourceStream)
        }
      } else if (current === deviceSegmenter.deviceId) {
        if (this.currentDeviceVideo === deviceNone.deviceId) {
          throw new Error('No camera available for virtual background')
        }
        const sourceTrack = this.stream.getVideoTracks()[0]
        if (!sourceTrack) {
          throw new Error('No camera available for virtual background')
        }
        segmentation = new VirtualBackgroundStream(
          setting.virtualBackground,
          () => {
            if (
              generation !== this.videoGeneration ||
              this.segmentation !== segmentation
            )
              return
            void this.updateVideo(
              this.currentDeviceVideo,
              this.currentVideoConstraints
            ).catch(error => {
              log('error', 'virtual_background_recovery_failed', String(error))
            })
          }
        )
        mediaStream = await segmentation.startStream(sourceTrack)
      } else if (
        previousSegmentation &&
        current === this.currentDeviceVideo &&
        constraints === undefined
      ) {
        mediaStream = previousSegmentation.createCameraStream()
      } else {
        mediaStream = await asyncGetVideoStream(
          current,
          constraints,
          cameraAttempt
        )
      }
    } catch (e) {
      if (this.pendingScreenGeneration === generation)
        this.pendingScreenGeneration = undefined
      segmentation?.destroyStream()
      if (generation !== this.videoGeneration) return false
      throw e
    }

    if (this.pendingScreenGeneration === generation)
      this.pendingScreenGeneration = undefined
    if (generation !== this.videoGeneration) {
      stopTracks(mediaStream)
      segmentation?.destroyStream()
      return false
    }
    const videoTracks = mediaStream.getVideoTracks()
    if (
      current !== deviceNone.deviceId &&
      !videoTracks.some(track => track.readyState === 'live')
    ) {
      stopTracks(mediaStream)
      segmentation?.destroyStream()
      throw new Error('No video track available')
    }

    const currentStream = this.stream
    currentStream.getVideoTracks().forEach(track => {
      track.onended = null
    })
    this.stream = new MediaStream([
      ...currentStream.getAudioTracks(),
      ...videoTracks,
    ])
    if (current === deviceScreen.deviceId) {
      videoTracks.forEach(track => {
        track.onended = () => {
          if (
            this.userStatus.screen &&
            this.stream.getVideoTracks().includes(track)
          ) {
            void this.stopScreenSharing()
          }
        }
      })
    }

    stopTracks(currentStream, 'video')
    if (previousSegmentation !== segmentation)
      previousSegmentation?.destroyStream()
    this.segmentation = segmentation
    this.virtualBackgroundEnabled =
      current === deviceSegmenter.deviceId ||
      (preserveVirtualBackground && segmentation !== null)
    const videoOn = current !== deviceNone.deviceId
    this.userStatus.videoStartedAt = videoOn
      ? this.userStatus.videoStartedAt || Date.now()
      : 0
    this.userStatus.screen = current === deviceScreen.deviceId
    const cameraSettings =
      segmentation?.getCameraSettings() || videoTracks[0]?.getSettings()
    const facingMode =
      cameraSettings?.facingMode || previousCameraSettings?.facingMode
    this.cameraFacingMode =
      facingMode === 'user' || facingMode === 'environment'
        ? facingMode
        : undefined
    if (
      ![
        deviceNone.deviceId,
        deviceSegmenter.deviceId,
        deviceScreen.deviceId,
      ].includes(current)
    ) {
      this.currentDeviceVideo = cameraSettings?.deviceId || current
      this.normalVideoRequest = {
        current: this.currentDeviceVideo,
        constraints,
      }
    }
    this.currentVideoConstraints = constraints
    this.sync()
    this.syncUserStatus(this.userStatus)
    await this.replaceTrack('video', videoTracks[0] || null)
    if (generation !== this.videoGeneration) return false
    return true
  }

  private async releaseCameraForRetry() {
    this.stream.getVideoTracks().forEach(track => {
      track.onended = null
    })
    stopTracks(this.stream, 'video')
    this.segmentation?.destroyStream()
    this.segmentation = null
    try {
      await this.replaceTrack('video', null)
    } catch (error) {
      log('warn', 'camera_switch_release_track_failed', String(error))
    }
  }

  private disableVideo() {
    const currentStream = this.stream
    currentStream.getVideoTracks().forEach(track => {
      track.onended = null
    })
    this.segmentation?.destroyStream()
    this.segmentation = null
    this.stream = new MediaStream(currentStream.getAudioTracks())
    stopTracks(currentStream, 'video')
    this.virtualBackgroundEnabled = false
    this.userStatus.videoStartedAt = 0
    this.userStatus.screen = false
    this.sync()
    this.syncUserStatus(this.userStatus)
  }

  private async disableVideoAfterCameraSwitchFailure() {
    this.disableVideo()
    try {
      await this.replaceTrack('video', null)
    } catch (error) {
      log('error', 'camera_switch_disable_track_failed', String(error))
    }
  }

  async switchCamera() {
    const currentTrack = this.stream.getVideoTracks()[0]
    if (
      !currentTrack ||
      this.userStatus.videoStartedAt === 0 ||
      this.userStatus.screen
    )
      return

    const switchId = crypto.randomUUID()
    const startedAt = performance.now()
    const settings =
      this.segmentation?.getCameraSettings() || currentTrack.getSettings()
    const currentDeviceId = settings.deviceId || this.currentDeviceVideo
    const originalDeviceId = this.currentDeviceVideo || currentDeviceId
    const originalConstraints = this.currentVideoConstraints
    const preserveVirtualBackground = this.virtualBackgroundEnabled
    let devices: MediaDeviceInfo[] = []
    try {
      devices = (await navigator.mediaDevices.enumerateDevices()).filter(
        device => device.kind === 'videoinput' && !!device.deviceId
      )
    } catch (error) {
      log('warn', 'camera_switch_enumerate_failed', String(error), { switchId })
    }

    const currentLabel =
      devices.find(device => device.deviceId === currentDeviceId)?.label || ''
    const actualFacingMode =
      settings.facingMode === 'user' || settings.facingMode === 'environment'
        ? settings.facingMode
        : undefined
    const currentFacingMode =
      actualFacingMode ||
      facingModeFromLabel(currentLabel) ||
      this.lastRequestedFacingMode
    const targetFacingMode = currentFacingMode
      ? oppositeFacingMode(currentFacingMode)
      : 'environment'
    const otherDevices = devices.filter(
      device => device.deviceId !== currentDeviceId
    )
    const labeledCandidate = otherDevices.find(
      device => facingModeFromLabel(device.label) === targetFacingMode
    )
    const candidate =
      labeledCandidate ||
      (otherDevices.length === 1 ? otherDevices[0] : undefined)
    const requestedConstraints: MediaTrackConstraints = candidate
      ? {
          height: { ideal: 480 },
          deviceId: { exact: candidate.deviceId },
        }
      : {
          height: { ideal: 480 },
          facingMode: { ideal: targetFacingMode },
        }
    let selectedConstraintType = candidate ? 'deviceId' : 'facingMode'
    let oldSourceReleased = false
    let fallbackUsed = false
    let attempt = 0

    const acquire = async (
      deviceId: string,
      constraints: MediaTrackConstraints,
      constraintType: string
    ) => {
      attempt++
      const attemptStartedAt = performance.now()
      const diagnostics = {
        switchId,
        attempt,
        oldSourceReleased,
        fallbackUsed,
        selectedConstraintType: constraintType,
        requestedFacingMode: targetFacingMode,
        currentDeviceId,
        candidateCount: devices.length,
      }
      log('info', 'camera_switch_attempt', '', {
        ...diagnostics,
        requestedFacingMode: targetFacingMode,
        candidateCount: devices.length,
        status: 'started',
      })
      try {
        const applied = await this.updateVideo(
          deviceId,
          constraints,
          false,
          preserveVirtualBackground,
          diagnostics
        )
        if (!applied) throw new CameraSwitchSupersededError()
        const returnedTrack = this.stream.getVideoTracks()[0]
        const returnedSettings =
          this.segmentation?.getCameraSettings() || returnedTrack?.getSettings()
        const switchConfirmed = cameraSwitchConfirmation(
          currentDeviceId,
          currentFacingMode,
          targetFacingMode,
          returnedSettings?.deviceId,
          returnedSettings?.facingMode
        )
        log('info', 'camera_switch_attempt', '', {
          ...diagnostics,
          durationMs: Math.round(performance.now() - attemptStartedAt),
          returnedFacingMode: returnedSettings?.facingMode,
          returnedDeviceId: returnedSettings?.deviceId,
          switchConfirmed: switchConfirmed === 'succeeded',
          status: switchConfirmed,
        })
        return returnedSettings
      } catch (error) {
        const errorDiagnostics = cameraErrorDiagnostics(error)
        log(
          error instanceof CameraSwitchSupersededError ? 'info' : 'warn',
          'camera_switch_attempt',
          String(error),
          {
            ...diagnostics,
            ...errorDiagnostics,
            durationMs: Math.round(performance.now() - attemptStartedAt),
            status:
              error instanceof CameraSwitchSupersededError
                ? 'superseded'
                : 'failed',
          }
        )
        throw error
      }
    }

    let activeConstraints = requestedConstraints
    let lastError: unknown
    try {
      await acquire(
        candidate?.deviceId || currentDeviceId,
        activeConstraints,
        selectedConstraintType
      )
    } catch (error) {
      lastError = error
      if (candidate && isConstraintError(error)) {
        fallbackUsed = true
        selectedConstraintType = 'facingMode'
        activeConstraints = {
          height: { ideal: 480 },
          facingMode: { ideal: targetFacingMode },
        }
        try {
          await acquire(
            currentDeviceId,
            activeConstraints,
            selectedConstraintType
          )
          lastError = undefined
        } catch (fallbackError) {
          lastError = fallbackError
        }
      }
    }

    if (lastError !== undefined && isResourceError(lastError)) {
      fallbackUsed = true
      oldSourceReleased = true
      await this.releaseCameraForRetry()
      try {
        await acquire(
          candidate?.deviceId || currentDeviceId,
          activeConstraints,
          selectedConstraintType
        )
        lastError = undefined
      } catch (retryError) {
        lastError = retryError
        if (candidate && selectedConstraintType === 'deviceId') {
          selectedConstraintType = 'facingMode'
          activeConstraints = {
            height: { ideal: 480 },
            facingMode: { ideal: targetFacingMode },
          }
          try {
            await acquire(
              currentDeviceId,
              activeConstraints,
              selectedConstraintType
            )
            lastError = undefined
          } catch (fallbackError) {
            lastError = fallbackError
          }
        }
      }
    }

    if (lastError instanceof CameraSwitchSupersededError) {
      log('info', 'camera_switch_result', '', {
        switchId,
        currentDeviceId,
        attemptCount: attempt,
        durationMs: Math.round(performance.now() - startedAt),
        status: 'superseded',
      })
      return
    }

    if (lastError === undefined) {
      const returnedTrack = this.stream.getVideoTracks()[0]
      const returnedSettings =
        this.segmentation?.getCameraSettings() || returnedTrack?.getSettings()
      const returnedFacingMode =
        returnedSettings?.facingMode === 'user' ||
        returnedSettings?.facingMode === 'environment'
          ? returnedSettings.facingMode
          : facingModeFromLabel(
              devices.find(
                device => device.deviceId === returnedSettings?.deviceId
              )?.label || ''
            )
      this.lastRequestedFacingMode = returnedFacingMode || targetFacingMode
      if (returnedFacingMode && this.cameraFacingMode !== returnedFacingMode) {
        this.cameraFacingMode = returnedFacingMode
        this.sync()
      }
      const switchConfirmed = cameraSwitchConfirmation(
        currentDeviceId,
        currentFacingMode,
        targetFacingMode,
        returnedSettings?.deviceId,
        returnedSettings?.facingMode
      )
      log('info', 'camera_switch_result', '', {
        switchId,
        currentDeviceId,
        requestedFacingMode: targetFacingMode,
        returnedFacingMode: returnedSettings?.facingMode,
        returnedDeviceId: returnedSettings?.deviceId,
        candidateCount: devices.length,
        selectedConstraintType,
        attemptCount: attempt,
        oldSourceReleased,
        fallbackUsed,
        durationMs: Math.round(performance.now() - startedAt),
        switchConfirmed: switchConfirmed === 'succeeded',
        status: switchConfirmed,
      })
      return
    }

    if (oldSourceReleased) {
      try {
        const restoreDeviceId = settings.deviceId || originalDeviceId
        const restoreConstraints: MediaTrackConstraints = {
          ...originalConstraints,
          deviceId: restoreDeviceId ? { exact: restoreDeviceId } : undefined,
        }
        const restored = await this.updateVideo(
          restoreDeviceId,
          restoreConstraints,
          true,
          preserveVirtualBackground,
          {
            switchId,
            attempt: attempt + 1,
            oldSourceReleased,
            fallbackUsed: true,
            selectedConstraintType: 'restoreDeviceId',
            requestedFacingMode: targetFacingMode,
            currentDeviceId,
            candidateCount: devices.length,
          }
        )
        if (!restored) {
          log('info', 'camera_switch_result', '', {
            switchId,
            currentDeviceId,
            attemptCount: attempt + 1,
            durationMs: Math.round(performance.now() - startedAt),
            status: 'superseded_during_restore',
          })
          return
        }
        log('warn', 'camera_switch_result', String(lastError), {
          ...cameraErrorDiagnostics(lastError),
          switchId,
          currentDeviceId,
          restoredDeviceId: this.currentDeviceVideo,
          candidateCount: devices.length,
          attemptCount: attempt + 1,
          oldSourceReleased,
          fallbackUsed: true,
          restored: true,
          durationMs: Math.round(performance.now() - startedAt),
          status: 'failed_restored',
        })
      } catch (restoreError) {
        await this.disableVideoAfterCameraSwitchFailure()
        log('error', 'camera_switch_result', String(lastError), {
          ...cameraErrorDiagnostics(lastError),
          switchId,
          currentDeviceId,
          candidateCount: devices.length,
          attemptCount: attempt + 1,
          oldSourceReleased,
          fallbackUsed: true,
          restored: false,
          restoreError: String(restoreError),
          durationMs: Math.round(performance.now() - startedAt),
          status: 'failed_video_disabled',
        })
        throw lastError
      }
    } else {
      log('error', 'camera_switch_result', String(lastError), {
        ...cameraErrorDiagnostics(lastError),
        switchId,
        currentDeviceId,
        candidateCount: devices.length,
        attemptCount: attempt,
        oldSourceReleased,
        fallbackUsed,
        durationMs: Math.round(performance.now() - startedAt),
        status: 'failed',
      })
    }
    throw lastError
  }

  async setCurrentDeviceVideo(
    current: string,
    constraints?: MediaTrackConstraints
  ) {
    const pending = this.pendingVideoRequest
    if (pending?.current === current && pending.constraints === constraints) {
      return pending.promise
    }
    const request = {
      current,
      constraints,
      promise: this.updateVideo(current, constraints).then(() => undefined),
    }
    this.pendingVideoRequest = request
    try {
      await request.promise
    } finally {
      if (this.pendingVideoRequest === request) {
        this.pendingVideoRequest = undefined
      }
    }
  }

  private waitForTracks(generation: number): Promise<boolean> {
    if (this.stream.getTracks().length) return Promise.resolve(true)
    return new Promise(resolve => {
      let settled = false
      const finish = (result: boolean) => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        this.removeEventListener(event.type, onSync)
        if (this.cancelTrackWait === cancel) this.cancelTrackWait = undefined
        resolve(result)
      }
      const onSync = () => {
        if (this.stream.getTracks().length) finish(true)
      }
      const cancel = () => finish(false)
      const timer = setTimeout(() => finish(false), 10000)
      this.cancelTrackWait = cancel
      this.addEventListener(event.type, onSync)
      if (!this.isRunningGeneration(generation)) finish(false)
      else onSync()
    })
  }

  private armWatchdog() {
    if (this.timer === undefined) {
      this.timer = window.setInterval(() => this.run(), 5000)
    }
  }

  private setFailedState() {
    this.userStatus.state = StreamState.Failed
    this.syncUserStatus(this.userStatus)
    this.sync()
  }

  start(force = false): Promise<void> {
    if (!hasWebRtc() || this.mediaNegotiationFailed) return Promise.resolve()
    if (!force && this.wantsRunning && (this.session || this.startOperation)) {
      return this.startOperation?.promise || Promise.resolve()
    }
    this.wantsRunning = true
    const generation = ++this.generation
    this.cancelTrackWait?.()
    const cleanup = this.session
      ? this.retireSession(this.session)
      : this.retiringSession

    const operation = (async () => {
      try {
        await cleanup
        if (!this.isRunningGeneration(generation)) return
        if (this.stream.getTracks().length === 0) {
          log('info', 'whip_start_wait_tracks', '', { id: this.id })
          const gotTracks = await this.waitForTracks(generation)
          if (!this.isRunningGeneration(generation)) return
          if (!gotTracks) {
            log(
              'warn',
              'whip_start_no_tracks',
              'timed out waiting for media tracks',
              { id: this.id }
            )
            this.setFailedState()
            this.armWatchdog()
            return
          }
        }
        if (!this.isRunningGeneration(generation)) return

        log('info', 'whip_start', '', { id: this.id })
        const shouldWatch = await this.publishWithFallback(generation)
        if (shouldWatch && this.isRunningGeneration(generation)) {
          this.armWatchdog()
        }
      } catch (e) {
        if (this.isRunningGeneration(generation)) {
          log('error', 'whip_start_failed', String(e), { id: this.id })
          this.setFailedState()
          this.armWatchdog()
        }
      } finally {
        if (this.startOperation?.generation === generation)
          this.startOperation = undefined
      }
    })()
    this.startOperation = { generation, promise: operation }
    return operation
  }

  async stop() {
    this.wantsRunning = false
    this.generation++
    this.cancelTrackWait?.()
    if (this.timer !== undefined) {
      clearInterval(this.timer)
      this.timer = undefined
    }
    const cleanup = this.session
      ? this.retireSession(this.session)
      : this.retiringSession
    this.startOperation = undefined
    this.videoMode = 'preferred'
    this.mediaNegotiationFailed = false
    this.userStatus.state = StreamState.Closed
    this.sync()
    await cleanup
  }

  restart(): Promise<void> {
    return this.start(true)
  }

  run() {
    if (
      !this.wantsRunning ||
      this.startOperation ||
      this.mediaNegotiationFailed
    )
      return
    const session = this.session
    if (
      session &&
      this.userStatus.state === StreamState.Connected &&
      !session.rtpLogged &&
      !session.checking
    ) {
      session.checking = true
      void sampleRtp(session.pc).then(
        rtp => {
          session.checking = false
          if (
            this.session === session &&
            this.isRunningGeneration(session.generation) &&
            rtp.some(sample => sample.packets > 0)
          ) {
            log('info', 'whip_rtp', '', { id: this.id, rtp })
            session.rtpLogged = true
          }
        },
        () => {
          session.checking = false
        }
      )
    }
    const restartStates = [
      StreamState.Disconnected,
      StreamState.Closed,
      StreamState.Failed,
    ]
    if (restartStates.includes(this.userStatus.state)) {
      log('warn', 'whip_watchdog_restart', this.userStatus.state, {
        id: this.id,
      })
      void this.restart()
    }
  }
}

const contexts: WHIPContext[] = []

export default function useWhipClient(id: string): ShallowRef<WHIPData> {
  const newContext = (id: string) => {
    const context = new WHIPContext(id)
    contexts.push(context)
    return context
  }

  const context = contexts.find(ctx => ctx.id === id) || newContext(id)
  const data = shallowRef(context.export())
  const update = () => {
    data.value = context.export()
  }
  context.addEventListener(event.type, update)
  onScopeDispose(() => {
    context.removeEventListener(event.type, update)
  })
  return data
}
