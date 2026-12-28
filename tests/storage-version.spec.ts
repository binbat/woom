import { expect, test } from '@playwright/test'

test('resets localStorage before reading state when server version changes', async ({
  page,
  request,
}) => {
  const versionRes = await request.get('/api/version')
  expect(versionRes.status()).toBe(200)
  expect(versionRes.headers()['cache-control']).toBe('no-store')
  const apiVersion = (await versionRes.json()) as {
    version: string
    commit: string
    buildTime: string
  }
  expect(apiVersion.version).toBeTruthy()
  expect(typeof apiVersion.commit).toBe('string')
  expect(apiVersion.buildTime).toBeTruthy()

  await page.goto('/')
  const version = await page.evaluate(() =>
    localStorage.getItem('woom-version')
  )
  expect(version).toBe(apiVersion.version)

  await page.evaluate(() => {
    localStorage.setItem('name', 'current-user')
    localStorage.setItem(
      'setting-storage',
      JSON.stringify({ language: 'zh-CN' })
    )
  })
  await page.reload()
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem('name')))
    .toBe('current-user')
  await expect
    .poll(() => page.evaluate(() => document.documentElement.lang))
    .toBe('zh-CN')

  await page.evaluate(() => {
    localStorage.setItem('woom-version', 'previous-build')
    localStorage.setItem('name', 'stale-user')
    localStorage.setItem('token', 'stale-token')
    localStorage.setItem('stale-key', 'stale-value')
    sessionStorage.setItem('session-key', 'session-value')
  })
  await page.reload()

  expect(await page.evaluate(() => localStorage.getItem('woom-version'))).toBe(
    apiVersion.version
  )
  expect(await page.evaluate(() => localStorage.getItem('name'))).toBeNull()
  expect(await page.evaluate(() => localStorage.getItem('token'))).toBeNull()
  expect(
    await page.evaluate(() => localStorage.getItem('stale-key'))
  ).toBeNull()
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          JSON.parse(localStorage.getItem('setting-storage') || '{}').language
      )
    )
    .toBe('en')
  await expect
    .poll(() => page.evaluate(() => document.documentElement.lang))
    .toBe('en')
  expect(await page.evaluate(() => sessionStorage.getItem('session-key'))).toBe(
    'session-value'
  )

  await page.evaluate(() => {
    localStorage.setItem('name', 'kept-on-new-version-check')
    localStorage.setItem(
      'setting-storage',
      JSON.stringify({ language: 'zh-CN' })
    )
  })
  await page.route('**/api/version', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        version: 'next-build',
        commit: 'deadbeef',
        buildTime: '2026-12-23T00:00:00Z',
      }),
    })
  )
  await page.reload()

  expect(await page.evaluate(() => localStorage.getItem('woom-version'))).toBe(
    'next-build'
  )
  expect(await page.evaluate(() => localStorage.getItem('name'))).toBeNull()
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          JSON.parse(localStorage.getItem('setting-storage') || '{}').language
      )
    )
    .toBe('en')
})

test('preserves localStorage when version endpoint is unavailable', async ({
  page,
}) => {
  await page.goto('/')
  await page.evaluate(() => {
    localStorage.setItem('woom-version', 'previous-build')
    localStorage.setItem('name', 'offline-user')
    localStorage.setItem(
      'setting-storage',
      JSON.stringify({ language: 'zh-CN' })
    )
  })
  await page.route('**/api/version', route => route.fulfill({ status: 503 }))
  await page.reload()

  expect(await page.evaluate(() => localStorage.getItem('woom-version'))).toBe(
    'previous-build'
  )
  expect(await page.evaluate(() => localStorage.getItem('name'))).toBe(
    'offline-user'
  )
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          JSON.parse(localStorage.getItem('setting-storage') || '{}').language
      )
    )
    .toBe('zh-CN')
  await expect
    .poll(() => page.evaluate(() => document.documentElement.lang))
    .toBe('zh-CN')
})

test('preserves a new session created after the first version check fails', async ({
  page,
}) => {
  let firstCheck = true
  await page.route('**/api/version', async route => {
    if (firstCheck) {
      firstCheck = false
      await new Promise(resolve => setTimeout(resolve, 3500))
      await route.fulfill({ status: 503 })
      return
    }
    await route.continue()
  })
  await page.goto('/')
  await expect(page.getByTestId('new-meeting')).toBeVisible()
  await page.evaluate(() => {
    localStorage.setItem('token', 'fresh-token')
    localStorage.setItem('stream', 'fresh-user')
    localStorage.setItem('name', 'fresh-user')
  })

  await page.reload()

  await expect
    .poll(() => page.evaluate(() => localStorage.getItem('token')))
    .toBe('fresh-token')
  expect(await page.evaluate(() => localStorage.getItem('stream'))).toBe(
    'fresh-user'
  )
  expect(await page.evaluate(() => localStorage.getItem('name'))).toBe(
    'fresh-user'
  )
  expect(
    await page.evaluate(() => localStorage.getItem('woom-version'))
  ).not.toBeNull()
})

test('clears a pre-version identity on the first successful check', async ({
  page,
  request,
}) => {
  const versionRes = await request.get('/api/version')
  const { version } = (await versionRes.json()) as { version: string }
  await page.goto('/')
  await page.evaluate(() => {
    localStorage.removeItem('woom-version')
    localStorage.setItem('token', 'pre-version-token')
    localStorage.setItem('stream', 'pre-version-user')
  })

  await page.reload()

  expect(await page.evaluate(() => localStorage.getItem('token'))).toBeNull()
  expect(await page.evaluate(() => localStorage.getItem('stream'))).toBeNull()
  expect(await page.evaluate(() => localStorage.getItem('woom-version'))).toBe(
    version
  )
})
