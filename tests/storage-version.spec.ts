import { expect, test } from '@playwright/test'

test('resets localStorage before reading state from a different build', async ({
  page,
}) => {
  await page.goto('/')
  const version = await page.evaluate(() =>
    localStorage.getItem('woom-version')
  )
  expect(version).toBeTruthy()
  if (!version) throw new Error('Build version is missing from localStorage')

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
    version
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
})
