import { onScopeDispose, type ShallowRef, shallowRef } from 'vue'
import { WHEPClient } from 'whip-whep/whep'
import { type Stream, StreamState, token } from '../../lib/api'
import { log } from '../../lib/log'
import { type RtpSample, sampleRtp } from '../../lib/rtp'
import { Context, type Data, event } from './whxp'

interface WHEPData extends Data {
  connStatus: string
  playbackIssue: 'video' | 'recovery' | undefined
  setRemoteStatus: (userStatus: Stream) => void
  setVideoEnabled: (enabled: boolean) => Promise<void>
}

interface ViewSession {
  generation: number
  client: WHEPClient
  pc: RTCPeerConnection
  onStateChange: () => void
  view?: Promise<void>
  cleanup?: Promise<void>
  checking?: boolean
  audioPackets?: number
  videoFrames?: number
  rtpLogged?: boolean
}

const MAX_RECOVERY_ATTEMPTS = 3
const RECOVERY_BASE_DELAY = 10_000
const HEALTHY_RESET_DELAY = 30_000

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
  private mutedTicks = 0
  private videoEnabled = true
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
    if (
      userStatus.video !== this.remoteStatus.video ||
      userStatus.screen !== this.remoteStatus.screen
    ) {
      this.resetRecovery()
    }
    this.remoteStatus = userStatus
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
      this.mutedTicks = 0
      if (pc.connectionState !== 'connected') this.healthySince = undefined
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
    }
  }

  private setFailedState() {
    this.userStatus.state = StreamState.Failed
    this.connStatus = StreamState.Failed
    this.sync()
  }

  start(force = false): Promise<void> {
    if (!force && this.wantsRunning && (this.session || this.startOperation)) {
      return this.startOperation?.promise || Promise.resolve()
    }
    if (!this.wantsRunning) this.resetRecovery()
    this.wantsRunning = true
    this.healthySince = undefined
    const generation = ++this.generation
    const previous = this.session
    this.session = undefined
    this.mutedTicks = 0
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
          session.view = session.client.view(
            session.pc,
            `${location.origin}/whep/${this.id}`,
            token
          )
          await session.view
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
    this.mutedTicks = 0
    this.setPlaybackIssue(undefined)
  }

  private setPlaybackIssue(issue: WHEPData['playbackIssue']) {
    if (this.playbackIssue === issue) return
    this.playbackIssue = issue
    this.sync()
  }

  private recover(reason: string, rtp?: RtpSample[]) {
    this.healthySince = undefined
    if (this.recoveryAttempts >= MAX_RECOVERY_ATTEMPTS) {
      if (this.playbackIssue !== 'recovery') {
        log('warn', 'whep_recovery_exhausted', reason, {
          id: this.id,
          attempts: this.recoveryAttempts,
          rtp,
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
      rtp,
    })
    // Keep the budget across replacement sessions. Only explicit reconnect,
    // publisher changes or sustained media recovery may reset it.
    void this.start(true)
  }

  private async checkMedia(session: ViewSession) {
    session.checking = true
    let rtp: RtpSample[] | undefined
    try {
      rtp = await sampleRtp(session.pc)
    } catch {
      // Some browsers omit RTP stats; track state still provides a fallback.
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
    const video = inbound?.filter(sample => sample.kind === 'video')
    const videoFrames = video?.some(sample => sample.frames !== undefined)
      ? video.reduce((sum, sample) => sum + (sample.frames ?? 0), 0)
      : undefined
    const audioReceiving =
      audioPackets !== undefined
        ? audioPackets > (session.audioPackets ?? 0)
        : this.stream.getAudioTracks().some(track => !track.muted)
    const videoReceiving =
      videoFrames !== undefined
        ? videoFrames > (session.videoFrames ?? 0)
        : this.stream.getVideoTracks().some(track => !track.muted)
    session.audioPackets = audioPackets
    session.videoFrames = videoFrames

    const expectsVideo = this.videoEnabled && this.remoteStatus.video
    const videoRejected =
      expectsVideo &&
      session.pc.getTransceivers().some(transceiver => {
        const direction = transceiver.currentDirection
        return (
          transceiver.receiver.track.kind === 'video' &&
          direction !== null &&
          direction !== 'recvonly' &&
          direction !== 'sendrecv'
        )
      })
    if (expectsVideo && (!videoReceiving || videoRejected)) {
      this.healthySince = undefined
      this.mutedTicks++
      if (this.mutedTicks < 2) return
      if (!this.playbackIssue) {
        log('warn', 'whep_video_unavailable', '', {
          id: this.id,
          reason: videoRejected ? 'video_rejected' : 'video_not_decoding',
          audioReceiving,
          rtp,
        })
        this.setPlaybackIssue('video')
      }
      // A rejected video m-line is permanent for this negotiation. If audio
      // is flowing, keep its PeerConnection and tracks intact even when video
      // is muted or receives packets that the browser cannot decode.
      if (!videoRejected && !audioReceiving) this.recover('media_stalled', rtp)
      return
    }
    this.mutedTicks = 0
    if (this.playbackIssue === 'video' || videoReceiving) {
      this.setPlaybackIssue(undefined)
    }
    if (expectsVideo || !this.remoteStatus.audio || audioReceiving) {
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
    if (entry.references === 0) {
      void context.stop()
      const index = contexts.indexOf(entry)
      if (index >= 0) contexts.splice(index, 1)
    }
  })
  return data
}
