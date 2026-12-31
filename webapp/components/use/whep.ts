import { onScopeDispose, type ShallowRef, shallowRef } from 'vue'
import { WHEPClient } from 'whip-whep/whep'
import { type Stream, StreamState, token } from '../../lib/api'
import { log } from '../../lib/log'
import { type RtpSample, sampleRtp } from '../../lib/rtp'
import { hasWebRtc } from '../../lib/util'
import { localStreamId } from '../../store/atoms'
import { Context, type Data, event } from './whxp'

interface WHEPData extends Data {
  connStatus: string
  playbackIssue: 'video' | 'recovery' | undefined
  setPlaybackElement: (element: HTMLVideoElement | null | undefined) => void
  setRemoteStatus: (userStatus: Stream) => void
  setVideoEnabled: (enabled: boolean) => Promise<void>
}

interface ViewSession {
  generation: number
  client: WHEPClient
  pc: RTCPeerConnection
  onStateChange: () => void
  signaledAt?: number
  view?: Promise<void>
  cleanup?: Promise<void>
  checking?: boolean
  audioPackets?: number
  videoCounters?: VideoCounters
  playback?: PlaybackSample
  videoPlayed?: boolean
  videoFramesWaiting?: boolean
  rtpLogged?: boolean
  statsFailureLogged?: boolean
}

interface VideoCounters {
  packets?: number
  framesReceived?: number
  frames?: number
  keyFramesDecoded?: number
}

interface PlaybackSample {
  currentTime: number
  presentedFrames?: number
  readyState: number
  paused: boolean
  ended: boolean
  attached: boolean
}

const MAX_RECOVERY_ATTEMPTS = 3
const RECOVERY_BASE_DELAY = 10_000
const HEALTHY_RESET_DELAY = 30_000
const VIDEO_STALL_DELAY = 10_000
const VIDEO_RECONNECT_DELAY = 30_000
const CONNECT_TIMEOUT = 15_000

function sumVideo(samples: RtpSample[], field: keyof VideoCounters) {
  const counters = samples.flatMap(sample => sample[field] ?? [])
  return counters.length
    ? counters.reduce((total, counter) => total + counter, 0)
    : undefined
}

function counterDelta(current?: number, before?: number) {
  if (current === undefined) return undefined
  return current >= (before ?? 0) ? current - (before ?? 0) : current
}

export class WHEPContext extends Context {
  cache: WHEPData
  remoteStatus: Stream
  connStatus: string = StreamState.New

  private session: ViewSession | undefined
  private generation = 0
  private wantsRunning = false
  private startOperation:
    | { generation: number; promise: Promise<void> }
    | undefined
  private videoEnabled = true
  private playbackElement: HTMLVideoElement | null | undefined
  private videoStalledSince: number | undefined
  private videoRecovery: 'rebind' | 'reconnect' | 'exhausted' | undefined
  private videoReconnectUsed = false
  private recoveryAttempts = 0
  private nextRecoveryAt = 0
  private healthySince: number | undefined
  private playbackIssue: WHEPData['playbackIssue']

  constructor(id: string) {
    super(id)
    this.cache = this.clone()
    this.remoteStatus = { ...this.userStatus }
  }

  setRemoteStatus = (userStatus: Stream) => {
    const videoChanged =
      userStatus.videoStartedAt > 0 !== this.remoteStatus.videoStartedAt > 0 ||
      (userStatus.screenStartedAt != null) !==
        (this.remoteStatus.screenStartedAt != null)
    this.remoteStatus = userStatus
    if (videoChanged) {
      this.videoStalledSince = undefined
      this.healthySince = undefined
      if (this.videoRecovery === 'rebind') this.videoRecovery = undefined
      if (this.session) {
        this.session.videoPlayed = false
        this.session.videoFramesWaiting = false
      }
      if (userStatus.videoStartedAt === 0) this.clearVideoIssue()
    }
  }

  setPlaybackElement = (element: HTMLVideoElement | null | undefined) => {
    if (element === this.playbackElement) return
    this.playbackElement = element
    this.onVisibilityChange()
  }

  private onVisibilityChange = () => {
    this.videoStalledSince = undefined
    this.healthySince = undefined
    if (this.session) this.session.playback = undefined
  }

  setVideoEnabled = async (enabled: boolean) => {
    if (this.videoEnabled === enabled) return
    this.videoEnabled = enabled
    if (this.wantsRunning) await this.restart()
  }

  clone(): WHEPData {
    return {
      id: this.id,
      stream: this.stream,
      connStatus: this.connStatus,
      playbackIssue: this.playbackIssue,
      userStatus: this.userStatus,
      stop: () => this.stop(),
      start: () => this.start(),
      restart: () => this.restart(),
      setPlaybackElement: this.setPlaybackElement,
      setRemoteStatus: (userStatus: Stream) => this.setRemoteStatus(userStatus),
      setVideoEnabled: (enabled: boolean) => this.setVideoEnabled(enabled),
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

  private clearStream() {
    this.stream.getTracks().forEach(track => {
      track.stop()
    })
    this.stream = new MediaStream()
    this.sync()
  }

  private createSession(generation: number): ViewSession {
    const pc = new RTCPeerConnection()
    const session: ViewSession = {
      generation,
      client: new WHEPClient(),
      pc,
      onStateChange: () => {},
    }
    session.onStateChange = () => {
      if (
        this.session !== session ||
        !this.isRunningGeneration(session.generation)
      )
        return
      this.userStatus.state = pc.connectionState as StreamState
      this.connStatus = pc.connectionState
      if (pc.connectionState !== 'connected') this.onVisibilityChange()
      if (
        this.userStatus.state === StreamState.Failed ||
        this.userStatus.state === StreamState.Disconnected
      ) {
        log('warn', 'whep_state', pc.connectionState, { id: this.id })
      }
      this.sync()
    }
    pc.addEventListener('connectionstatechange', session.onStateChange)
    if (this.videoEnabled) {
      pc.addTransceiver('video', { direction: 'recvonly' })
    }
    pc.addTransceiver('audio', { direction: 'recvonly' })
    pc.ontrack = ev => {
      if (
        this.session !== session ||
        !this.isRunningGeneration(session.generation)
      )
        return
      if (!this.stream.getTracks().includes(ev.track)) {
        this.stream = new MediaStream([...this.stream.getTracks(), ev.track])
        this.sync()
      }
    }
    return session
  }

  private cleanupSession(session: ViewSession): Promise<void> {
    if (session.cleanup) return session.cleanup
    session.cleanup = (async () => {
      const { client, pc } = session
      pc.removeEventListener('connectionstatechange', session.onStateChange)
      pc.onconnectionstatechange = null
      pc.onicecandidate = null
      pc.ontrack = null
      pc.close()
      try {
        if (session.view) await session.view.catch(() => {})
        await client.stop()
      } catch {
        // Signaling can fail before an upstream resource exists.
      } finally {
        pc.close()
      }
    })()
    return session.cleanup
  }

  private armWatchdog() {
    if (this.timer === undefined) {
      this.timer = window.setInterval(() => this.run(), 5000)
      document.addEventListener('visibilitychange', this.onVisibilityChange)
    }
  }

  private setFailedState() {
    this.userStatus.state = StreamState.Failed
    this.connStatus = StreamState.Failed
    this.sync()
  }

  start(force = false): Promise<void> {
    if (!hasWebRtc()) {
      this.setFailedState()
      return Promise.resolve()
    }
    if (!force && this.wantsRunning && (this.session || this.startOperation)) {
      return this.startOperation?.promise || Promise.resolve()
    }
    if (!this.wantsRunning) this.resetRecovery()
    this.wantsRunning = true
    this.healthySince = undefined
    const generation = ++this.generation
    const previous = this.session
    this.session = undefined
    this.videoStalledSince = undefined
    this.clearStream()
    const cleanup = previous ? this.cleanupSession(previous) : Promise.resolve()

    const operation = (async () => {
      try {
        await cleanup
        if (!this.isRunningGeneration(generation)) return
        log('info', 'whep_start', '', { id: this.id })
        const session = this.createSession(generation)
        this.session = session
        this.userStatus.state = StreamState.Signaled
        this.connStatus = StreamState.Signaled
        this.sync()
        try {
          const clientQuery = localStreamId.value
            ? `?client=${encodeURIComponent(localStreamId.value)}`
            : ''
          session.view = session.client.view(
            session.pc,
            `${location.origin}/whep/${this.id}${clientQuery}`,
            token
          )
          await session.view
          session.signaledAt = Date.now()
        } catch (e) {
          if (
            this.session === session &&
            this.isRunningGeneration(generation)
          ) {
            log('error', 'whep_view_failed', String(e), { id: this.id })
            this.setFailedState()
          }
        }
        if (this.session !== session || !this.isRunningGeneration(generation)) {
          await this.cleanupSession(session)
          return
        }
        this.armWatchdog()
      } catch (e) {
        if (this.isRunningGeneration(generation)) {
          log('error', 'whep_start_failed', String(e), { id: this.id })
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
    this.resetRecovery()
    if (this.timer !== undefined) {
      clearInterval(this.timer)
      this.timer = undefined
      document.removeEventListener('visibilitychange', this.onVisibilityChange)
    }
    const session = this.session
    this.session = undefined
    this.startOperation = undefined
    this.clearStream()
    this.userStatus.state = StreamState.Closed
    this.connStatus = StreamState.Closed
    this.sync()
    if (session) await this.cleanupSession(session)
  }

  restart(): Promise<void> {
    this.resetRecovery()
    return this.start(true)
  }

  private resetRecovery() {
    this.recoveryAttempts = 0
    this.nextRecoveryAt = 0
    this.healthySince = undefined
    this.videoStalledSince = undefined
    this.videoRecovery = undefined
    this.videoReconnectUsed = false
    this.setPlaybackIssue(undefined)
  }

  private clearVideoIssue() {
    this.videoStalledSince = undefined
    this.videoRecovery = undefined
    if (this.playbackIssue === 'video') this.setPlaybackIssue(undefined)
  }

  private setPlaybackIssue(issue: WHEPData['playbackIssue']) {
    if (this.playbackIssue === issue) return
    this.playbackIssue = issue
    this.sync()
  }

  private recover(reason: string, diagnostics?: Record<string, unknown>) {
    this.healthySince = undefined
    if (this.recoveryAttempts >= MAX_RECOVERY_ATTEMPTS) {
      if (this.playbackIssue !== 'recovery') {
        log('warn', 'whep_recovery_exhausted', reason, {
          id: this.id,
          attempts: this.recoveryAttempts,
          ...diagnostics,
        })
        this.setPlaybackIssue('recovery')
      }
      return
    }
    if (Date.now() < this.nextRecoveryAt) return
    const delay = RECOVERY_BASE_DELAY * 2 ** this.recoveryAttempts
    this.recoveryAttempts++
    this.nextRecoveryAt = Date.now() + delay
    log('warn', 'whep_watchdog_restart', reason, {
      id: this.id,
      attempt: this.recoveryAttempts,
      nextDelayMs:
        this.recoveryAttempts < MAX_RECOVERY_ATTEMPTS ? delay : undefined,
      ...diagnostics,
    })
    // Keep the budget across replacement sessions until an explicit restart
    // or sustained media recovery.
    void this.start(true)
  }

  private checkVideo(
    session: ViewSession,
    samples: RtpSample[],
    audioReceiving: boolean,
    rtp?: RtpSample[]
  ) {
    const element = this.playbackElement
    // An explicitly hidden Player can still own the audio subscription.
    if (element === null || document.visibilityState === 'hidden') return false
    const track = this.stream.getVideoTracks()[0]
    const trackLive = track?.readyState === 'live' && !track.muted
    const videoRejected = session.pc.getTransceivers().some(transceiver => {
      const direction = transceiver.currentDirection
      return (
        transceiver.receiver.track.kind === 'video' &&
        direction !== null &&
        direction !== 'recvonly' &&
        direction !== 'sendrecv'
      )
    })
    const videoTransceivers = session.pc
      .getTransceivers()
      .filter(transceiver => transceiver.receiver.track.kind === 'video')
      .map(transceiver => {
        let codecs: {
          mimeType: string
          payloadType: number
          clockRate: number
        }[] = []
        try {
          codecs = transceiver.receiver
            .getParameters()
            .codecs.map(({ mimeType, payloadType, clockRate }) => ({
              mimeType,
              payloadType,
              clockRate,
            }))
        } catch {
          // Codec parameters are not exposed by every browser implementation.
        }
        return {
          direction: transceiver.direction,
          currentDirection: transceiver.currentDirection,
          mid: transceiver.mid,
          codecs,
        }
      })
    const counters = {
      packets: sumVideo(samples, 'packets'),
      framesReceived: sumVideo(samples, 'framesReceived'),
      frames: sumVideo(samples, 'frames'),
      keyFramesDecoded: sumVideo(samples, 'keyFramesDecoded'),
    }
    const previous = session.videoCounters
    const deltas = {
      packets: counterDelta(counters.packets, previous?.packets),
      framesReceived: counterDelta(
        counters.framesReceived,
        previous?.framesReceived
      ),
      framesDecoded: counterDelta(counters.frames, previous?.frames),
      keyFramesDecoded: counterDelta(
        counters.keyFramesDecoded,
        previous?.keyFramesDecoded
      ),
    }
    session.videoCounters = counters

    const source = element?.srcObject
    const quality = element?.getVideoPlaybackQuality?.()
    const playback = element && {
      currentTime: element.currentTime,
      presentedFrames:
        quality && quality.totalVideoFrames - quality.droppedVideoFrames,
      readyState: element.readyState,
      paused: element.paused,
      ended: element.ended,
      attached:
        !!track &&
        source instanceof MediaStream &&
        source.getVideoTracks().includes(track),
    }
    const previousPlayback = session.playback
    session.playback = playback
    const canPlay =
      playback?.attached &&
      playback.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA &&
      !playback.paused &&
      !playback.ended
    const playbackDelta =
      playback && previousPlayback?.attached
        ? playback.currentTime - previousPlayback.currentTime
        : undefined
    const presentedFramesDelta =
      playback?.presentedFrames !== undefined &&
      previousPlayback?.presentedFrames !== undefined &&
      (playback.presentedFrames > 0 || previousPlayback.presentedFrames > 0)
        ? playback.presentedFrames - previousPlayback.presentedFrames
        : undefined
    const decoded = (deltas.framesDecoded ?? 0) > 0
    const progressed = playback
      ? canPlay && (presentedFramesDelta ?? playbackDelta ?? 0) > 0
      : counters.frames === undefined
        ? trackLive
        : decoded

    if (progressed || (!previousPlayback && canPlay && element?.videoWidth)) {
      session.videoPlayed = true
    }
    // Complete frames waiting to decode, or decoded frames waiting to render,
    // are evidence of a stall. Raw RTP progress alone is not a frame clock.
    if (progressed) {
      session.videoFramesWaiting = false
    } else if (
      (previous?.framesReceived !== undefined &&
        (deltas.framesReceived ?? 0) > 0) ||
      (previousPlayback?.attached && decoded)
    ) {
      session.videoFramesWaiting = true
    }
    const staticScreen =
      this.remoteStatus.screenStartedAt != null &&
      !this.playbackIssue &&
      session.videoPlayed &&
      trackLive &&
      (playback ? canPlay : true) &&
      !session.videoFramesWaiting

    if (!videoRejected && (progressed || staticScreen)) {
      this.videoStalledSince = undefined
      if (progressed && (this.playbackIssue || this.videoRecovery)) {
        log('info', 'whep_video_recovered', '', {
          id: this.id,
          recovery: this.videoRecovery ?? 'playback_resumed',
          videoDeltas: deltas,
          playbackDelta,
          presentedFramesDelta,
        })
        this.clearVideoIssue()
        this.setPlaybackIssue(undefined)
      }
      return true
    }

    const now = Date.now()
    this.videoStalledSince ??= now
    const stalledFor = now - this.videoStalledSince
    if (stalledFor < VIDEO_STALL_DELAY) return false

    const reason = videoRejected
      ? 'video_rejected'
      : playback?.attached && (decoded || playback.paused || playback.ended)
        ? 'video_playback_stalled'
        : 'video_not_decoding'
    const missingInitialFrame =
      !session.videoPlayed &&
      (deltas.packets ?? 0) > 0 &&
      (deltas.framesReceived ?? 0) === 0 &&
      (deltas.framesDecoded ?? 0) === 0
    let diagnosis = 'video_playback_progress_stopped'
    let suggestedAction = 'check_remote_publisher_and_browser_playback_state'
    if (videoRejected) {
      diagnosis = 'video_transceiver_not_negotiated_for_receive'
      suggestedAction =
        'compare_video_transceiver_direction_and_codec_with_publisher_sdp'
    } else if (!track) {
      diagnosis = 'remote_video_track_missing'
      suggestedAction = 'check_remote_publisher_video_state_and_whep_answer'
    } else if (track.readyState !== 'live' || track.muted) {
      diagnosis =
        track.readyState !== 'live'
          ? 'remote_video_track_ended'
          : 'remote_video_track_muted'
      suggestedAction =
        'check_publisher_camera_state_and_live777_media_forwarding'
    } else if (this.remoteStatus.audioStartedAt > 0 && !audioReceiving) {
      diagnosis = 'audio_and_video_media_not_progressing'
      suggestedAction =
        'check_peer_connection_ice_state_and_stun_turn_connectivity'
    } else if (missingInitialFrame) {
      diagnosis = 'video_rtp_without_complete_initial_frame'
      suggestedAction = 'restart_whep_to_request_a_fresh_keyframe'
    } else if (counters.packets === undefined) {
      diagnosis = 'video_rtp_stats_unavailable'
      suggestedAction =
        'check_whep_rtp_stats_failure_and_use_track_state_as_fallback'
    } else if (counters.packets === 0) {
      diagnosis = 'no_inbound_video_rtp_packets'
      suggestedAction = 'check_publisher_video_rtp_and_live777_forwarding'
    } else if ((deltas.packets ?? 0) === 0) {
      diagnosis = 'inbound_video_rtp_packets_stopped'
      suggestedAction = 'check_publisher_video_rtp_and_live777_forwarding'
    } else if ((deltas.framesReceived ?? 0) > 0 && !decoded) {
      diagnosis = 'video_packets_received_but_not_decoded'
      suggestedAction = 'compare_negotiated_codec_with_browser_decoder_support'
    } else if (
      decoded &&
      (!playback?.attached || playback.paused || playback.ended)
    ) {
      diagnosis = 'decoded_video_not_attached_or_playing'
      suggestedAction = 'check_player_element_binding_and_playback_policy'
    }
    const diagnostics = {
      id: this.id,
      reason,
      diagnosis,
      suggestedAction,
      audioReceiving,
      remote: {
        video: this.remoteStatus.videoStartedAt > 0,
        screen: this.remoteStatus.screenStartedAt != null,
      },
      track: track && { muted: track.muted, readyState: track.readyState },
      videoTransceivers,
      videoDeltas: deltas,
      playback: playback && {
        ...playback,
        progress: playbackDelta,
        presentedFramesDelta,
      },
      visibility: document.visibilityState,
      recovery: this.videoRecovery,
      stalledForMs: stalledFor,
      rtp,
    }
    if (!this.playbackIssue) {
      log('warn', 'whep_video_unavailable', '', diagnostics)
      this.setPlaybackIssue('video')
    }
    if (videoRejected) return false

    if (missingInitialFrame && !this.videoReconnectUsed) {
      this.videoReconnectUsed = true
      this.videoRecovery = 'reconnect'
      log('warn', 'whep_watchdog_restart', 'initial_frame_missing', {
        ...diagnostics,
        recovery: this.videoRecovery,
      })
      void this.start(true)
      return false
    }

    if (
      !this.videoRecovery &&
      element &&
      playback?.attached &&
      source instanceof MediaStream &&
      source.getAudioTracks().length === 0
    ) {
      this.videoRecovery = 'rebind'
      log('info', 'whep_video_recovery', 'rebind', diagnostics)
      // The Player routes audio separately. Rebinding only this element leaves
      // the audio renderer and the WHEP session running.
      element.srcObject = null
      element.srcObject = source
      session.playback = undefined
      void element.play().catch(error => {
        if (this.session === session && this.playbackElement === element) {
          const errorName =
            error instanceof Error && /^[A-Za-z]{1,40}$/.test(error.name)
              ? error.name
              : 'Error'
          log('warn', 'whep_video_recovery_failed', 'playback_rebind', {
            ...diagnostics,
            errorName,
            diagnosis: 'video_element_play_rejected',
            suggestedAction:
              'check_browser_playback_policy_and_player_element_lifecycle',
          })
        }
      })
      return false
    }

    const audioLive =
      audioReceiving ||
      this.stream
        .getAudioTracks()
        .some(track => track.readyState === 'live' && !track.muted)
    if (!audioLive) {
      this.recover('media_stalled', diagnostics)
    } else if (this.videoRecovery === 'reconnect') {
      this.videoRecovery = 'exhausted'
      log('warn', 'whep_video_recovery_failed', 'video_stalled', diagnostics)
    } else if (
      element &&
      !this.videoReconnectUsed &&
      stalledFor >= VIDEO_RECONNECT_DELAY &&
      (session.videoPlayed || (counters.packets ?? 0) > 0)
    ) {
      this.videoReconnectUsed = true
      this.videoRecovery = 'reconnect'
      log('warn', 'whep_watchdog_restart', 'video_stalled', {
        ...diagnostics,
        recovery: this.videoRecovery,
      })
      void this.start(true)
    }
    return false
  }

  private async checkMedia(session: ViewSession) {
    session.checking = true
    let rtp: RtpSample[] | undefined
    try {
      rtp = await sampleRtp(session.pc)
    } catch (error) {
      // Some browsers omit RTP stats; track state still provides a fallback.
      if (!session.statsFailureLogged) {
        const errorName =
          error instanceof Error && /^[A-Za-z]{1,40}$/.test(error.name)
            ? error.name
            : 'Error'
        log('warn', 'whep_rtp_stats_failed', '', {
          id: this.id,
          errorName,
          diagnosis: 'browser_does_not_provide_peer_connection_stats',
          suggestedAction:
            'check_browser_webrtc_stats_support_and_use_track_state_as_fallback',
        })
        session.statsFailureLogged = true
      }
    } finally {
      session.checking = false
    }
    if (
      this.session !== session ||
      !this.isRunningGeneration(session.generation) ||
      this.userStatus.state !== StreamState.Connected
    )
      return

    if (!session.rtpLogged && rtp?.some(sample => sample.packets > 0)) {
      log('info', 'whep_rtp', '', { id: this.id, rtp })
      session.rtpLogged = true
    }
    const inbound = rtp?.filter(sample => sample.direction === 'inbound')
    const audio = inbound?.filter(sample => sample.kind === 'audio')
    const audioPackets = audio?.length
      ? audio.reduce((sum, sample) => sum + sample.packets, 0)
      : undefined
    const audioReceiving =
      audioPackets !== undefined
        ? (counterDelta(audioPackets, session.audioPackets) ?? 0) > 0
        : this.stream
            .getAudioTracks()
            .some(track => track.readyState === 'live' && !track.muted)
    session.audioPackets = audioPackets

    const expectsVideo =
      this.videoEnabled && this.remoteStatus.videoStartedAt > 0
    if (!expectsVideo) {
      this.clearVideoIssue()
    }
    const healthy = expectsVideo
      ? this.checkVideo(
          session,
          inbound?.filter(sample => sample.kind === 'video') ?? [],
          audioReceiving,
          rtp
        )
      : this.remoteStatus.audioStartedAt === 0 || audioReceiving
    if (healthy) {
      this.healthySince ??= Date.now()
      if (Date.now() - this.healthySince >= HEALTHY_RESET_DELAY) {
        this.resetRecovery()
      }
    } else {
      this.healthySince = undefined
    }
  }

  async run() {
    if (
      !this.wantsRunning ||
      this.startOperation ||
      this.remoteStatus.state !== StreamState.Connected
    )
      return
    const restartStates = [
      StreamState.Disconnected,
      StreamState.Closed,
      StreamState.Failed,
    ]
    if (restartStates.includes(this.userStatus.state)) {
      this.recover(this.userStatus.state)
      return
    }
    const session = this.session
    if (
      session?.signaledAt !== undefined &&
      [StreamState.New, StreamState.Signaled, StreamState.Connecting].includes(
        this.userStatus.state
      ) &&
      Date.now() - session.signaledAt >= CONNECT_TIMEOUT
    ) {
      this.recover('connection_timeout', {
        connectionState: session.pc.connectionState,
        remoteState: this.remoteStatus.state,
      })
      return
    }
    if (
      this.userStatus.state === StreamState.Connected &&
      session &&
      !session.checking
    ) {
      await this.checkMedia(session)
    }
  }
}

interface ContextEntry {
  context: WHEPContext
  references: number
  disposeQueued?: boolean
}

const contexts: ContextEntry[] = []

export default function useWhepClient(id: string): ShallowRef<WHEPData> {
  let entry = contexts.find(item => item.context.id === id)
  if (!entry) {
    entry = { context: new WHEPContext(id), references: 0 }
    contexts.push(entry)
  }
  entry.references++
  const context = entry.context
  const data = shallowRef(context.export())
  const update = () => {
    data.value = context.export()
  }
  context.addEventListener(event.type, update)
  onScopeDispose(() => {
    context.removeEventListener(event.type, update)
    entry.references--
    if (entry.references === 0 && !entry.disposeQueued) {
      entry.disposeQueued = true
      queueMicrotask(() => {
        entry.disposeQueued = false
        if (entry.references === 0) {
          void context.stop()
          const index = contexts.indexOf(entry)
          if (index >= 0) contexts.splice(index, 1)
        }
      })
    }
  })
  return data
}
