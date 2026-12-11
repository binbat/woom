import { expect, test } from '@playwright/test'
import { endMeeting, endMeetingBestEffort } from './helper'

const stages = {
  realtimeAsr: 'realtimeAsr',
  correction: 'correction',
  translation: 'translation',
  transcription: 'transcription',
  minutes: 'minutes',
  cleanup: 'cleanup',
} as const

type Stage = keyof typeof stages
type ModelOption = { id: string; label: string }
type ModelCatalog = Record<Stage, ModelOption[]>

test('every advertised AI model choice can be selected for a meeting', async ({
  request,
}) => {
  const userResponse = await request.post('/user/')
  expect(userResponse.ok()).toBe(true)
  const user = (await userResponse.json()) as {
    streamId: string
    token: string
  }
  const headers = { Authorization: `Bearer ${user.token}` }
  const roomResponse = await request.post('/room/', { headers })
  expect(roomResponse.ok()).toBe(true)
  const room = (await roomResponse.json()) as { roomId: string }
  const roomId = room.roomId
  let ended = false

  try {
    const runId = `online-ai-config-${Date.now()}`
    const marked = await request.patch(`/room/${roomId}`, {
      headers,
      data: { topic: runId },
    })
    expect(marked.ok()).toBe(true)
    const joined = await request.post(`/room/${roomId}/join`, {
      headers,
      data: { name: runId },
    })
    expect(joined.ok()).toBe(true)

    const catalogResponse = await request.get('/ai/models', { headers })
    expect(catalogResponse.ok()).toBe(true)
    const catalog = (await catalogResponse.json()) as ModelCatalog
    let roomStateResponse = await request.get(`/room/${roomId}`, { headers })
    expect(roomStateResponse.ok()).toBe(true)
    let roomState = (await roomStateResponse.json()) as {
      meeting: {
        meetingNo: string
        aiVersion: number
        ai: Record<string, string>
      }
    }
    const meetingNo = roomState.meeting.meetingNo
    let version = roomState.meeting.aiVersion

    for (const stage of Object.keys(stages) as Stage[]) {
      const options = catalog[stage]
      expect(Array.isArray(options), `missing catalog stage ${stage}`).toBe(
        true
      )
      expect(options.length, `empty catalog stage ${stage}`).toBeGreaterThan(0)
      for (const option of options) {
        const currentModel = roomState.meeting.ai[stages[stage]] ?? ''
        const expectedVersion = version + (currentModel === option.id ? 0 : 1)
        const selection = {
          ...roomState.meeting.ai,
          [stages[stage]]: option.id,
        }
        const updated = await request.patch(`/room/${roomId}/ai`, {
          headers,
          data: { meetingNo, version, ai: selection },
        })
        expect(
          updated.status(),
          `${stage}/${option.id || '(default)'} should be accepted`
        ).toBe(204)
        version = expectedVersion

        roomStateResponse = await request.get(`/room/${roomId}`, { headers })
        expect(roomStateResponse.ok()).toBe(true)
        roomState = (await roomStateResponse.json()) as typeof roomState
        expect(roomState.meeting.aiVersion).toBe(version)
        expect(roomState.meeting.ai[stages[stage]]).toBe(option.id)
      }
    }

    await endMeeting(request, roomId, user.token)
    ended = true
  } finally {
    if (!ended) {
      await endMeetingBestEffort(request, roomId, user.token)
    }
  }
})
