import { expect, test } from '@playwright/test'
import type { WHIPContext } from '../../webapp/components/use/whip'

declare global {
  interface Window {
    whipRecovery: {
      calls: number
      pc: RTCPeerConnection
      setState: (state: RTCPeerConnectionState) => void
    }
  }
}

test('WHIP gives each disconnect a full one-second grace period', async ({
  page,
}) => {
  await page.route('**/__whip_recovery', route =>
    route.fulfill({ contentType: 'text/html', body: '<html></html>' })
  )
  await page.route('**/log', route => route.fulfill({ status: 204 }))
  await page.goto('/__whip_recovery')
  await page.clock.install()
  await page.evaluate(async () => {
    const moduleUrl = '/components/use/whip.ts'
    const { WHIPContext } = (await import(
      moduleUrl
    )) as typeof import('../../webapp/components/use/whip')
    const context: WHIPContext = new WHIPContext('test-stream')
    const internal = context as unknown as {
      wantsRunning: boolean
      generation: number
      session: { pc: RTCPeerConnection }
      createSession: (
        generation: number,
        mode: 'preferred'
      ) => { pc: RTCPeerConnection }
    }
    internal.wantsRunning = true
    internal.generation = 1
    internal.session = internal.createSession(1, 'preferred')
    let state: RTCPeerConnectionState = 'connected'
    const pc = internal.session.pc
    Object.defineProperty(pc, 'connectionState', {
      configurable: true,
      get: () => state,
    })
    window.whipRecovery = {
      calls: 0,
      pc,
      setState(next) {
        state = next
        pc.dispatchEvent(new Event('connectionstatechange'))
      },
    }
    context.restart = async () => {
      window.whipRecovery.calls++
    }
  })

  await page.evaluate(() => window.whipRecovery.setState('disconnected'))
  await page.clock.runFor(500)
  await page.evaluate(() => window.whipRecovery.setState('connected'))
  await page.clock.runFor(1_500)
  expect(await page.evaluate(() => window.whipRecovery.calls)).toBe(0)

  await page.evaluate(() => window.whipRecovery.setState('disconnected'))
  await page.clock.runFor(500)
  expect(await page.evaluate(() => window.whipRecovery.calls)).toBe(0)
  await page.clock.runFor(600)
  expect(await page.evaluate(() => window.whipRecovery.calls)).toBe(1)

  await page.evaluate(() => {
    window.whipRecovery.calls = 0
    window.whipRecovery.setState('connected')
  })
  await page.evaluate(() => window.whipRecovery.setState('disconnected'))
  await page.clock.runFor(500)
  await page.evaluate(() => window.whipRecovery.setState('connected'))
  await page.clock.runFor(100)
  await page.evaluate(() => window.whipRecovery.setState('disconnected'))
  await page.clock.runFor(500)
  expect(await page.evaluate(() => window.whipRecovery.calls)).toBe(0)
  await page.clock.runFor(600)
  expect(await page.evaluate(() => window.whipRecovery.calls)).toBe(1)
  await page.evaluate(() => window.whipRecovery.pc.close())
})
