import type { APIRequestContext, Browser, Page } from '@playwright/test'
import { expect, test } from '@playwright/test'
import { endMeeting, endMeetingBestEffort } from './helper'

type ModelOption = { id: string; label: string }
type ModelCatalog = Record<
  | 'realtimeAsr'
  | 'correction'
  | 'translation'
  | 'transcription'
  | 'minutes'
  | 'cleanup',
  ModelOption[]
>
type AiSelection = Record<keyof ModelCatalog, string>
type AiUsage = {
  feature: string
  provider: string
  model: string
  status: string
  completeness: string
}
type ExpectedUsage = {
  feature: string
  providers: string[]
  model?: string
}
type MeetingRecord = {
  meetingNo: string
  recordings: unknown[]
  captions: {
    text: string
    isFinal: boolean
    translations: Record<string, string>
  }[]
  audioTranscriptionStatus: string
  audioTranscriptionError?: string
  audioTranscript: string
  minutes: string
  polishedTranscript: string
}

const stages = [
  'realtimeAsr',
  'correction',
  'translation',
  'transcription',
  'minutes',
  'cleanup',
] as const

async function getCatalog(
  request: APIRequestContext,
  headers: Record<string, string>
): Promise<ModelCatalog> {
  const response = await request.get('/ai/models', { headers })
  expect(response.ok(), 'AI model catalog should be available').toBe(true)
  const catalog = (await response.json()) as ModelCatalog
  for (const stage of stages) {
    expect(
      Array.isArray(catalog[stage]),
      `catalog should include ${stage}`
    ).toBe(true)
    expect(
      catalog[stage].length,
      `catalog should configure ${stage}`
    ).toBeGreaterThan(0)
  }
  return catalog
}

function option(catalog: ModelCatalog, stage: keyof ModelCatalog, id: string) {
  return catalog[stage].find(candidate => candidate.id === id)
}

function pickTextOption(
  catalog: ModelCatalog,
  stage: 'minutes' | 'cleanup'
): ModelOption | undefined {
  const configured = catalog[stage].filter(candidate => candidate.id !== '')
  return (
    configured.find(candidate =>
      candidate.label.toLowerCase().includes('deepseek')
    ) ??
    configured.find(candidate => candidate.id === 'primary') ??
    configured.find(candidate => candidate.id === 'secondary') ??
    configured.find(candidate => candidate.id === 'ollama') ??
    configured[0]
  )
}

function providersFor(option: ModelOption): string[] {
  if (option.id === 'ollama') return ['ollama']
  if (option.id === 'local') return ['local']
  if (option.id === 'qwen') return ['qwen']
  if (option.id === 'deepseek') return ['deepseek']

  const identity = `${option.id} ${option.label}`.toLowerCase()
  if (
    identity.includes('local') ||
    identity.includes('paraformer') ||
    identity.includes('sherpa')
  ) {
    return ['local']
  }
  if (identity.includes('ollama')) return ['ollama']
  if (option.id === 'primary' || option.id === 'secondary') {
    if (identity.includes('deepseek')) {
      return ['deepseek', 'qwen', 'openai-compatible']
    }
    if (identity.includes('qwen')) {
      return ['qwen', 'openai-compatible']
    }
    return ['openai-compatible', 'qwen', 'deepseek']
  }
  if (identity.includes('qwen')) return ['qwen']
  if (identity.includes('deepseek')) return ['deepseek']
  return [option.id]
}

function modelFor(option: ModelOption): string {
  return option.label.split('·').at(-1)?.trim() ?? option.label.trim()
}

function modelMatches(actual: string, expected?: string): boolean {
  if (!expected) return true
  if (actual === expected) return true
  const base = expected.replace(/-latest$/, '')
  return (
    actual.startsWith(`${base}-`) ||
    actual.startsWith(`${expected}:`) ||
    actual.endsWith(`/${expected}`)
  )
}

function defaultSelection(catalog: ModelCatalog): AiSelection {
  return Object.fromEntries(
    stages.map(stage => [
      stage,
      catalog[stage].find(item => item.id === '')?.id ?? '',
    ])
  ) as AiSelection
}

async function joinPublisher(
  browser: Browser,
  baseURL: string,
  roomId: string,
  streamId: string,
  token: string,
  name: string
): Promise<Page> {
  const page = await browser.newPage({ permissions: ['camera', 'microphone'] })
  await page.addInitScript(
    ({ token, streamId, name }) => {
      localStorage.setItem('token', token)
      localStorage.setItem('stream', streamId)
      localStorage.setItem('name', name)
      localStorage.setItem(
        'setting-storage',
        JSON.stringify({
          language: 'en',
          captionLanguage: 'en',
          captionTranslationEnabled: true,
        })
      )
    },
    { token, streamId, name }
  )
  await page.goto(new URL(`/${roomId}`, baseURL).href)
  await page.getByTestId('join-meeting').click()
  await page.getByTestId('name-input').fill(name)
  await page.getByTestId('join-room').click()
  await page.getByTestId('hang-up').waitFor({ timeout: 30_000 })
  return page
}

async function readRecords(
  request: APIRequestContext,
  headers: Record<string, string>,
  roomId: string
): Promise<MeetingRecord[]> {
  const response = await request.get(`/room/${roomId}/records`, { headers })
  expect(response.ok(), 'meeting records should be readable').toBe(true)
  return (await response.json()) as MeetingRecord[]
}

async function waitForRecord(
  request: APIRequestContext,
  headers: Record<string, string>,
  roomId: string,
  meetingNo: string,
  predicate: (record: MeetingRecord | undefined) => boolean,
  description: string
): Promise<MeetingRecord> {
  let found: MeetingRecord | undefined
  await expect
    .poll(
      async () => {
        found = (await readRecords(request, headers, roomId)).find(
          record => record.meetingNo === meetingNo
        )
        if (found?.audioTranscriptionStatus === 'failed') {
          throw new Error(
            found.audioTranscriptionError || 'audio transcription failed'
          )
        }
        return predicate(found)
      },
      { timeout: 90_000, intervals: [1_000, 2_000, 3_000] }
    )
    .toBe(true)
  if (!found) throw new Error(`Timed out waiting for ${description}`)
  return found
}

async function waitForUsage(
  request: APIRequestContext,
  headers: Record<string, string>,
  roomId: string,
  meetingNo: string,
  expected: ExpectedUsage[]
) {
  let records: AiUsage[] = []
  let fatalSourceError: string | undefined
  const formatExpected = ({ feature, providers, model }: ExpectedUsage) =>
    `${feature}(${providers.join('|')}${model ? `/${model}` : ''})`

  try {
    await expect
      .poll(
        async () => {
          const response = await request.get(
            `/room/${roomId}/usage?meetingNo=${encodeURIComponent(meetingNo)}`,
            { headers }
          )
          if (!response.ok()) {
            return expected.map(formatExpected)
          }
          const report = (await response.json()) as {
            records?: AiUsage[]
            sources?: Record<string, { available?: boolean; reason?: string }>
          }
          const aiReason = report.sources?.ai?.reason
          if (aiReason === 'disabled' || aiReason === 'unauthorized') {
            fatalSourceError = `AI usage metering is ${aiReason}`
            return []
          }
          records = report.records ?? []
          return expected
            .filter(
              ({ feature, providers, model }) =>
                !records.some(
                  record =>
                    record.feature === feature &&
                    providers.includes(record.provider) &&
                    modelMatches(record.model, model) &&
                    record.status === 'completed'
                )
            )
            .map(formatExpected)
        },
        { timeout: 90_000, intervals: [1_000, 2_000, 3_000] }
      )
      .toEqual([])
  } catch (error) {
    const observed =
      records.length > 0
        ? records
            .map(
              row => `${row.feature}:${row.provider}/${row.model}:${row.status}`
            )
            .join(', ')
        : 'none'
    const detail = error instanceof Error ? error.message : String(error)
    throw new Error(`${detail}\nObserved AI usage records: [${observed}]`, {
      cause: error,
    })
  }

  if (fatalSourceError) {
    throw new Error(fatalSourceError)
  }
}

async function runLivePipeline(
  request: APIRequestContext,
  browser: Browser,
  baseURL: string,
  selection: AiSelection,
  options: {
    record: boolean
    expectedUsage: ExpectedUsage[]
  }
) {
  const userResponse = await request.post('/user/')
  expect(userResponse.ok()).toBe(true)
  const user = (await userResponse.json()) as {
    streamId: string
    token: string
  }
  const headers = { Authorization: `Bearer ${user.token}` }
  const runId = `online-ai-${Date.now()}`
  const roomResponse = await request.post('/room/', {
    headers,
    data: { ai: selection },
  })
  expect(
    roomResponse.ok(),
    'meeting should accept the selected AI models'
  ).toBe(true)
  const room = (await roomResponse.json()) as { roomId: string }
  const roomId = room.roomId
  let page: Page | undefined

  try {
    const marked = await request.patch(`/room/${roomId}`, {
      headers,
      data: { topic: runId },
    })
    expect(marked.ok()).toBe(true)

    page = await joinPublisher(
      browser,
      baseURL,
      roomId,
      user.streamId,
      user.token,
      runId
    )
    const stateResponse = await request.get(`/room/${roomId}`, { headers })
    expect(stateResponse.ok()).toBe(true)
    const state = (await stateResponse.json()) as {
      meeting: { meetingNo: string }
    }
    const meetingNo = state.meeting.meetingNo

    const translation = await request.patch(
      `/room/${roomId}/caption-translation`,
      { headers, data: { enabled: true, language: 'en' } }
    )
    expect(translation.status()).toBe(204)

    if (options.record) {
      const started = await request.post(`/room/${roomId}/recording`, {
        headers,
      })
      expect(
        started.ok(),
        'recording should start for transcription testing'
      ).toBe(true)
    }

    await expect(
      page.getByTestId('caption-translation-en').first(),
      'a final caption should be translated by the selected provider'
    ).toBeVisible({ timeout: 90_000 })

    await endMeeting(request, roomId, user.token)

    let record = await waitForRecord(
      request,
      headers,
      roomId,
      meetingNo,
      row => (row?.captions.length ?? 0) > 0,
      'an archived caption'
    )
    expect(record.captions.some(caption => caption.isFinal)).toBe(true)
    expect(
      record.captions.some(caption => Boolean(caption.translations.en)),
      'the archive should contain a completed translation'
    ).toBe(true)

    if (options.record) {
      expect(record.recordings.length).toBeGreaterThan(0)
      const transcription = await request.post(
        `/room/${roomId}/records/${meetingNo}/transcription`,
        { headers }
      )
      expect(transcription.status()).toBe(202)
      record = await waitForRecord(
        request,
        headers,
        roomId,
        meetingNo,
        row => row?.audioTranscriptionStatus === 'completed',
        'completed audio transcription'
      )
      expect(record.audioTranscript.trim().length).toBeGreaterThan(0)

      const [minutes, cleanup] = await Promise.all([
        request.post(
          `/room/${roomId}/records/${meetingNo}/minutes?force=true`,
          { headers }
        ),
        request.post(
          `/room/${roomId}/records/${meetingNo}/cleanup?force=true`,
          { headers }
        ),
      ])
      expect(minutes.ok(), 'minutes provider should answer successfully').toBe(
        true
      )
      expect((await minutes.json()).minutes.trim().length).toBeGreaterThan(0)

      expect(cleanup.ok(), 'transcript cleanup provider should answer').toBe(
        true
      )
      expect(
        (await cleanup.json()).polishedTranscript.trim().length
      ).toBeGreaterThan(0)

      record = await waitForRecord(
        request,
        headers,
        roomId,
        meetingNo,
        row =>
          Boolean(row?.minutes.trim()) &&
          Boolean(row?.polishedTranscript.trim()),
        'archived minutes and polished transcript'
      )
    }

    await waitForUsage(
      request,
      headers,
      roomId,
      meetingNo,
      options.expectedUsage
    )
  } finally {
    await endMeetingBestEffort(request, roomId, user.token)
    await page?.close()
  }
}

test('local speech, hosted translation and archived AI routes return results', async ({
  browser,
  baseURL,
  request,
}) => {
  if (!baseURL) throw new Error('Online base URL is missing')
  const user = await (await request.post('/user/')).json()
  const catalog = await getCatalog(request, {
    Authorization: `Bearer ${user.token}`,
  })
  const localAsr = option(catalog, 'realtimeAsr', 'local')
  const localCorrection = option(catalog, 'correction', 'local')
  if (!localAsr || !localCorrection) {
    test.skip(true, 'local speech models are not configured')
    return
  }

  const translation = option(catalog, 'translation', 'qwen')
  const transcription = option(catalog, 'transcription', 'qwen')
  const minutes = pickTextOption(catalog, 'minutes')
  const cleanup = pickTextOption(catalog, 'cleanup')
  if (!translation || !transcription || !minutes || !cleanup) {
    test.skip(true, 'the hosted task providers are not configured')
    return
  }

  const selection: AiSelection = {
    ...defaultSelection(catalog),
    realtimeAsr: localAsr.id,
    correction: localCorrection.id,
    translation: translation.id,
    transcription: transcription.id,
    minutes: minutes.id,
    cleanup: cleanup.id,
  }
  await runLivePipeline(request, browser, baseURL, selection, {
    record: true,
    expectedUsage: [
      { feature: 'realtime_asr', providers: providersFor(localAsr) },
      {
        feature: 'caption_correction',
        providers: providersFor(localCorrection),
        model: modelFor(localCorrection),
      },
      {
        feature: 'translation',
        providers: providersFor(translation),
        model: modelFor(translation),
      },
      {
        feature: 'transcription',
        providers: providersFor(transcription),
        model: modelFor(transcription),
      },
      {
        feature: 'minutes',
        providers: providersFor(minutes),
        model: modelFor(minutes),
      },
      {
        feature: 'cleanup',
        providers: providersFor(cleanup),
        model: modelFor(cleanup),
      },
    ],
  })
})

test('Qwen realtime recognition and correction complete through the media path', async ({
  browser,
  baseURL,
  request,
}) => {
  if (!baseURL) throw new Error('Online base URL is missing')
  const user = await (await request.post('/user/')).json()
  const catalog = await getCatalog(request, {
    Authorization: `Bearer ${user.token}`,
  })
  const qwenAsr = option(catalog, 'realtimeAsr', 'qwen')
  const qwenCorrection = option(catalog, 'correction', 'qwen')
  const qwenTranslation = option(catalog, 'translation', 'qwen')
  if (!qwenAsr || !qwenCorrection || !qwenTranslation) {
    test.skip(true, 'Qwen live speech or translation models are not configured')
    return
  }

  const selection: AiSelection = {
    ...defaultSelection(catalog),
    realtimeAsr: qwenAsr.id,
    correction: qwenCorrection.id,
    translation: qwenTranslation.id,
  }
  await runLivePipeline(request, browser, baseURL, selection, {
    record: false,
    expectedUsage: [
      {
        feature: 'realtime_asr',
        providers: providersFor(qwenAsr),
        model: modelFor(qwenAsr),
      },
      {
        feature: 'caption_correction',
        providers: providersFor(qwenCorrection),
        model: modelFor(qwenCorrection),
      },
      {
        feature: 'translation',
        providers: providersFor(qwenTranslation),
        model: modelFor(qwenTranslation),
      },
    ],
  })
})
