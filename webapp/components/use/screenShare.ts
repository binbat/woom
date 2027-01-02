import { onScopeDispose, type ShallowRef, shallowRef } from 'vue'
import {
  ApiError,
  leaveMeeting,
  registerScreen,
  type Stream,
  StreamState,
  setPresence,
} from '../../lib/api'
import { deviceScreen } from '../../lib/device'
import { log } from '../../lib/log'
import { screenStreamId } from '../../lib/stream'
import { WHIPContext } from './whip'
import { event } from './whxp'

interface ScreenShareData {
  id: string
  stream: MediaStream
  userStatus: Stream
  starting: boolean
  registered: boolean
  videoUnavailable: boolean
  setUserName: (name: string) => void
  setUserAvatar: (avatar: string) => void
  setStream: (
    meetingId: string,
    constraints?: MediaTrackConstraints
  ) => Promise<void>
  updateStream: (constraints?: MediaTrackConstraints) => Promise<void>
  stop: () => Promise<void>
  restart: () => Promise<void>
  heartbeat: () => Promise<void>
}

class ScreenShareContext extends EventTarget {
  readonly id: string
  readonly whip: WHIPContext
  cache: ScreenShareData

  private meetingId = ''
  private registered = false
  private starting = false
  private sharing = false
  private generation = 0
  private startOperation:
    | { generation: number; promise: Promise<void> }
    | undefined
  private stopOperation: Promise<void> | undefined

  constructor(private readonly primaryStreamId: string) {
    super()
    this.id = screenStreamId(primaryStreamId)
    this.whip = new WHIPContext(this.id)
    this.cache = this.clone()
    this.whip.addEventListener(event.type, this.onSync)
    this.whip.setSyncUserStatus(status => {
      if (this.registered && this.meetingId) {
        void setPresence(this.meetingId, status, this.id)
      }
    })
  }

  private clone(): ScreenShareData {
    return {
      id: this.id,
      stream: this.whip.stream,
      userStatus: this.whip.userStatus,
      starting: this.starting,
      registered: this.registered,
      videoUnavailable: this.whip.cache.videoUnavailable,
      setUserName: name => this.whip.setUserName(name),
      setUserAvatar: avatar => this.whip.setUserAvatar(avatar),
      setStream: (meetingId, constraints) =>
        this.setStream(meetingId, constraints),
      updateStream: constraints => this.updateStream(constraints),
      stop: () => this.stop(),
      restart: () => this.restart(),
      heartbeat: () => this.heartbeat(),
    }
  }

  private sync() {
    this.cache = this.clone()
    this.dispatchEvent(new Event(event.type))
  }

  private onSync = () => {
    const sharing = this.whip.userStatus.screen === true
    const ended = this.sharing && !sharing
    this.sharing = sharing
    this.sync()
    if (ended && this.registered && !this.stopOperation) void this.stop()
  }

  private isCurrent(generation: number) {
    return generation === this.generation
  }

  private async cleanupRejectedRegistration(meetingId: string) {
    try {
      await leaveMeeting(meetingId, this.id)
    } catch (error) {
      log('warn', 'screen_registration_cleanup_failed', String(error), {
        id: this.id,
      })
    }
  }

  setStream(meetingId: string, constraints?: MediaTrackConstraints) {
    if (this.startOperation) return this.startOperation.promise
    if (this.registered && this.whip.userStatus.screen) {
      return this.updateStream(constraints)
    }

    const generation = ++this.generation
    const previousStop = this.stopOperation
    const operation = (async () => {
      try {
        if (previousStop) await previousStop
        if (!this.isCurrent(generation)) return
        this.meetingId = meetingId
        await this.whip.setCurrentDeviceVideo(
          deviceScreen.deviceId,
          constraints
        )
        if (!this.isCurrent(generation)) return

        const registration = await registerScreen(
          meetingId,
          this.primaryStreamId
        )
        if (!this.isCurrent(generation)) {
          await this.cleanupRejectedRegistration(meetingId)
          return
        }
        if (registration.streamId !== this.id) {
          throw new Error('Screen stream registration returned a different id')
        }
        this.registered = true
        this.sync()
        if (!(await setPresence(meetingId, this.whip.userStatus, this.id))) {
          throw new Error('Screen stream presence was rejected')
        }
        if (!this.isCurrent(generation)) return
        await this.whip.restart()
      } catch (error) {
        if (this.isCurrent(generation)) {
          await this.stop()
          throw error
        }
      } finally {
        if (this.isCurrent(generation)) {
          this.starting = false
          this.sync()
        }
        if (this.startOperation?.generation === generation) {
          this.startOperation = undefined
        }
      }
    })()
    this.starting = true
    this.startOperation = { generation, promise: operation }
    this.sync()
    return operation
  }

  async updateStream(constraints?: MediaTrackConstraints) {
    if (!this.whip.userStatus.screen) return
    await this.whip.setCurrentDeviceVideo(deviceScreen.deviceId, constraints)
  }

  stop() {
    if (this.stopOperation) return this.stopOperation
    const generation = ++this.generation
    const meetingId = this.meetingId
    const registered = this.registered
    this.registered = false
    this.starting = true
    this.startOperation = undefined
    this.sync()

    const operation = (async () => {
      try {
        try {
          await this.whip.revokeScreenSharing()
        } catch (error) {
          log('warn', 'screen_capture_cleanup_failed', String(error), {
            id: this.id,
          })
        }
        const cleanup: Promise<unknown>[] = [this.whip.stop()]
        if (meetingId && registered) {
          cleanup.push(leaveMeeting(meetingId, this.id))
        }
        const results = await Promise.allSettled(cleanup)
        results.forEach(result => {
          if (result.status === 'rejected') {
            log('warn', 'screen_share_cleanup_failed', String(result.reason), {
              id: this.id,
            })
          }
        })
      } finally {
        if (this.isCurrent(generation)) {
          this.meetingId = ''
          this.starting = false
          this.sharing = false
          this.sync()
        }
      }
    })()
    this.stopOperation = operation
    void operation.finally(() => {
      if (this.stopOperation === operation) this.stopOperation = undefined
    })
    return operation
  }

  async restart() {
    if (this.registered && this.whip.userStatus.screen) {
      await this.whip.restart()
    }
  }

  async heartbeat() {
    if (!this.registered || !this.meetingId) return
    if (await setPresence(this.meetingId, this.whip.userStatus, this.id)) return
    try {
      await registerScreen(this.meetingId, this.primaryStreamId)
      await setPresence(this.meetingId, this.whip.userStatus, this.id)
      if (
        [
          StreamState.Closed,
          StreamState.Disconnected,
          StreamState.Failed,
        ].includes(this.whip.userStatus.state)
      ) {
        await this.restart()
      }
    } catch (error) {
      if (error instanceof ApiError && [401, 403, 404].includes(error.status)) {
        await this.stop()
        return
      }
      log('warn', 'screen_presence_restore_failed', String(error), {
        id: this.id,
      })
    }
  }

  async dispose() {
    this.whip.setSyncUserStatus(() => {})
    await this.stop()
    this.whip.removeEventListener(event.type, this.onSync)
  }
}

const contexts = new Map<
  string,
  { context: ScreenShareContext; references: number }
>()

export default function useScreenShareClient(
  primaryStreamId: string
): ShallowRef<ScreenShareData> {
  let entry = contexts.get(primaryStreamId)
  if (!entry) {
    entry = {
      context: new ScreenShareContext(primaryStreamId),
      references: 0,
    }
    contexts.set(primaryStreamId, entry)
  }
  const { context } = entry
  entry.references++
  const data = shallowRef(context.cache)
  const update = () => {
    data.value = context.cache
  }
  context.addEventListener(event.type, update)
  onScopeDispose(() => {
    context.removeEventListener(event.type, update)
    const current = contexts.get(primaryStreamId)
    if (!current || current.context !== context) return
    current.references--
    if (current.references === 0) {
      contexts.delete(primaryStreamId)
      void context.dispose()
    }
  })
  return data
}
