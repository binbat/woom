import { expect, test } from '@playwright/test'
import { createMeeting, getApiToken, joinRoom } from './helper'

test('meeting owner sees exact traffic, token, caption and ASR totals in history', async ({
  page,
}) => {
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Usage owner')
  await expect(page.getByTestId('meeting-usage')).toHaveCount(0)
  const ended = await page.request.post(`/room/${roomId}/end`, {
    headers: { Authorization: `Bearer ${await getApiToken(page)}` },
  })
  expect(ended.ok()).toBe(true)
  await page.goto(`/${roomId}/records`)
  await expect(page.getByTestId('record-item')).toHaveCount(1)
  await page.getByTestId('record-expand').click()
  await page.route(`**/room/${roomId}/meetings/*/usage`, route =>
    route.fulfill({
      json: {
        meetingNo: 'meeting',
        traffic: {
          ingressBytes: '1024',
          egressBytes: '2500',
          totalBytes: '3524',
          turnClientIngressBytes: '40',
          turnClientEgressBytes: '60',
        },
        tokens: {
          input: '120',
          output: '80',
          total: '200',
          cachedInput: '40',
          uncachedInput: '80',
        },
        realtimeCaptions: {
          activeMs: '12345',
          sessions: 2,
          activeSessions: 0,
        },
        asr: {
          processedAudioMs: '10500',
          submittedAudioMs: '11000',
        },
        participants: [
          {
            participantId: 'speaker',
            traffic: {
              ingressBytes: '1024',
              egressBytes: '2500',
              totalBytes: '3524',
              turnClientIngressBytes: '40',
              turnClientEgressBytes: '60',
            },
            tokens: {
              input: '0',
              output: '0',
              total: '0',
              cachedInput: '0',
              uncachedInput: '0',
            },
            realtimeCaptions: {
              activeMs: '12345',
              sessions: 2,
              activeSessions: 0,
            },
            asr: {
              processedAudioMs: '10500',
              submittedAudioMs: '11000',
            },
          },
        ],
        attempts: [
          {
            id: 'ai:attempt-1',
            feature: 'minutes',
            provider: 'qwen',
            model: 'qwen-plus',
            status: 'completed',
            completeness: 'complete',
          },
        ],
        recordCount: 6,
        incompleteRecords: 0,
        observedAtMs: 1,
        recordsTruncated: false,
        turnAttributionIncomplete: false,
        sources: {
          media: { available: true, checkedAtMs: 1 },
          ai: { available: true, checkedAtMs: 1 },
        },
      },
    })
  )
  await page.getByTestId('usage-toggle').click()
  await expect(page.getByTestId('usage-traffic')).toContainText('3,524 B')
  await expect(page.getByTestId('usage-traffic')).toContainText('1,024 B')
  await expect(page.getByTestId('usage-traffic')).toContainText('2,500 B')
  await expect(page.getByTestId('usage-traffic')).toContainText('TURN')
  await expect(page.getByTestId('usage-tokens')).toContainText('200 tokens')
  await expect(page.getByTestId('usage-tokens')).toContainText('120 tokens')
  await expect(page.getByTestId('usage-tokens')).toContainText('80 tokens')
  await expect(page.getByTestId('usage-tokens')).toContainText('40 tokens')
  await expect(page.getByTestId('usage-realtime-captions')).toContainText(
    '12.345 s'
  )
  await expect(page.getByTestId('usage-realtime-captions')).toContainText(
    'Caption sessions: 2'
  )
  await expect(page.getByTestId('usage-asr')).toContainText('10.5 s')
  await expect(page.getByTestId('usage-asr')).toContainText('11 s')
  await expect(page.getByTestId('usage-incomplete')).toHaveCount(0)
  await page.getByTestId('usage-participants').locator('summary').click()
  const participant = page
    .getByTestId('usage-participant-row')
    .filter({ hasText: 'speaker' })
  await expect(participant).toContainText('3,524 B')
  await expect(participant).toContainText('12.345 s')
  await expect(participant).toContainText('10.5 s')
  await page.getByTestId('usage-audit-toggle').click()
  await expect(page.getByTestId('usage-attempt')).toContainText('qwen-plus')
  await expect(page.getByTestId('usage-audit-limit')).toContainText(
    'first 1 attempts'
  )

  await page.unroute(`**/room/${roomId}/meetings/*/usage`)
  await page.route(`**/room/${roomId}/meetings/*/usage`, async route => {
    const response = await route.fetch()
    const report = await response.json()
    await route.fulfill({
      json: { ...report, turnAttributionIncomplete: true },
    })
  })
  await page.getByTestId('usage-refresh').click()
  await expect(page.getByTestId('usage-incomplete')).toContainText(
    'TURN credential attribution failed'
  )
})
