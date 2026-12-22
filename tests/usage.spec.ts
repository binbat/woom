import { expect, test } from '@playwright/test'
import { createMeeting, getApiToken, joinRoom } from './helper'

test('meeting owner sees model consumption units in completed history, outside the call', async ({
  page,
}) => {
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Cost owner')
  await expect(page.getByTestId('meeting-usage')).toHaveCount(0)
  const ended = await page.request.post(`/room/${roomId}/end`, {
    headers: { Authorization: `Bearer ${await getApiToken(page)}` },
  })
  expect(ended.ok()).toBe(true)
  await page.goto(`/${roomId}/records`)
  await expect(page.getByTestId('record-item')).toHaveCount(1)
  await page.getByTestId('record-expand').click()
  await page.route(`**/room/${roomId}/usage?*`, route =>
    route.fulfill({
      json: {
        records: [
          {
            id: 'qwen-asr',
            context: {
              resourceId: 'meeting',
              participantId: 'speaker',
              purpose: 'camera',
              operationId: 'op',
            },
            category: 'ai',
            feature: 'realtime_asr',
            provider: 'qwen',
            model: 'fun-asr-realtime',
            status: 'completed',
            completeness: 'complete',
            accountingBoundary: 'provider-request-usage',
            measurements: { 'audio.input.ms': 5250 },
          },
          {
            id: 'paraformer-correction',
            context: {
              resourceId: 'meeting',
              participantId: 'speaker',
              purpose: 'caption_correction',
              operationId: 'op-2',
            },
            category: 'ai',
            feature: 'caption_correction',
            provider: 'local',
            model: 'paraformer-zh',
            status: 'completed',
            completeness: 'complete',
            accountingBoundary: 'local-audio-duration',
            measurements: { 'audio.input.ms': 2250 },
          },
          {
            id: 'qwen-text',
            context: {
              resourceId: 'meeting',
              participantId: '',
              purpose: 'minutes',
              operationId: 'op-3',
            },
            category: 'ai',
            feature: 'minutes',
            provider: 'qwen',
            model: 'qwen-plus',
            status: 'completed',
            completeness: 'complete',
            accountingBoundary: 'provider-request-usage',
            measurements: { 'input.tokens': 120, 'output.tokens': 80 },
          },
          {
            id: 'zipformer-asr',
            context: {
              resourceId: 'meeting',
              participantId: 'speaker',
              purpose: 'realtime_asr',
              operationId: 'op-4',
            },
            category: 'ai',
            feature: 'realtime_asr',
            provider: 'local',
            model: 'zipformer-zh-en',
            status: 'completed',
            completeness: 'complete',
            accountingBoundary: 'local-audio-duration',
            measurements: { 'audio.input.ms': 3000 },
          },
        ],
        standardCostNanos: { CNY: '800000000' },
        unpricedRecords: 3,
        incompleteRecords: 0,
        sources: {
          media: { available: true, checkedAtMs: 1 },
          ai: { available: true, checkedAtMs: 1 },
        },
      },
    })
  )
  await page.getByTestId('usage-toggle').click()
  await expect(
    page.getByTestId('usage-feature').filter({ hasText: 'fun-asr-realtime' })
  ).toContainText('5.25 s')
  await expect(
    page.getByTestId('usage-feature').filter({ hasText: 'paraformer-zh' })
  ).toContainText('2.25 s')
  await expect(
    page.getByTestId('usage-feature').filter({ hasText: 'zipformer-zh-en' })
  ).toContainText('3 s')
  await expect(
    page.getByTestId('usage-feature').filter({ hasText: 'qwen-plus' })
  ).toContainText('120 tokens')
  await expect(
    page.getByTestId('usage-feature').filter({ hasText: 'qwen-plus' })
  ).toContainText('80 tokens')
  await expect(page.getByTestId('usage-total')).toHaveCount(0)
  await expect(
    page.getByTestId('usage-feature').filter({ hasText: 'Live captions' })
  ).toHaveCount(2)
  await expect(page.getByTestId('usage-incomplete')).toHaveCount(0)
  await page.getByTestId('usage-participants').locator('summary').click()
  await expect(
    page.getByTestId('usage-participant-row').filter({ hasText: 'speaker' })
  ).toContainText('10.5 s')
  await page.getByTestId('usage-audit-toggle').click()
  const realtimeRecord = page
    .getByTestId('usage-record')
    .filter({ hasText: 'fun-asr-realtime' })
  await realtimeRecord.getByTestId('usage-record-toggle').click()
  await expect(realtimeRecord).toContainText('fun-asr-realtime')
})
