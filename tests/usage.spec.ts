import { expect, test } from '@playwright/test'
import { createMeeting, joinRoom } from './helper'

test('meeting owner sees standard costs and explicit incomplete accounting', async ({
  page,
}) => {
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Cost owner')
  await page.route(`**/room/${roomId}/usage?*`, route =>
    route.fulfill({
      json: {
        records: [
          {
            id: 'record',
            context: {
              resourceId: 'meeting',
              participantId: 'speaker',
              purpose: 'camera',
              operationId: 'op',
            },
            category: 'media',
            feature: 'media',
            provider: 'live777',
            model: '',
            status: 'active',
            completeness: 'complete',
            costStatus: 'standard',
            accountingBoundary: 'transport',
            measurements: { 'sfu.transport.egress.bytes': 1000000000 },
            costs: [
              {
                rate: {
                  id: 'network-v1',
                  currency: 'CNY',
                  metric: 'sfu.transport.egress.bytes',
                  unitQuantity: 1000000000,
                  unitCostNanos: 800000000,
                },
                quantity: 1000000000,
                amountNanos: '800000000',
              },
            ],
          },
        ],
        standardCostNanos: { CNY: '800000000' },
        unpricedRecords: 1,
        incompleteRecords: 1,
        sources: {
          media: { available: true, checkedAtMs: 1 },
          ai: { available: false, checkedAtMs: 1 },
        },
      },
    })
  )
  await page.getByTestId('usage-toggle').click()
  await expect(page.getByTestId('usage-total')).toContainText('CNY 0.8')
  await expect(page.getByTestId('usage-feature')).toContainText(
    'Media transfer'
  )
  await expect(page.getByTestId('usage-incomplete')).toBeVisible()
  await page.getByTestId('usage-audit-toggle').click()
  await page.getByTestId('usage-record-toggle').click()
  await expect(page.getByTestId('usage-record')).toContainText('network-v1')

  await page.route(`**/room/${roomId}/usage?*`, route =>
    route.fulfill({
      json: {
        records: [],
        standardCostNanos: {},
        unpricedRecords: 0,
        incompleteRecords: 0,
        sources: {},
      },
    })
  )
  await page.getByTestId('usage-toggle').click()
  await page.getByTestId('usage-toggle').click()
  await expect(page.getByTestId('usage-unpriced')).toBeVisible()
  await expect(page.getByTestId('usage-total')).toHaveCount(0)
})
