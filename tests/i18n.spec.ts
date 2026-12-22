import { expect, test } from '@playwright/test'
import {
  errorText,
  formatDate,
  formatDuration,
  locale,
  t,
} from '../webapp/lib/i18n'
import en from '../webapp/locales/en.json' with { type: 'json' }
import zhCN from '../webapp/locales/zh-CN.json' with { type: 'json' }
import {
  ADMIN_PASSWORD,
  ADMIN_USER,
  createMeeting,
  expectVideoPlaying,
  joinMeetingFromWelcome,
  joinRoom,
  openSettings,
} from './helper'

test.use({ locale: 'zh-CN' })

test('translations have matching keys and interpolation parameters', () => {
  expect(Object.keys(zhCN).sort()).toEqual(Object.keys(en).sort())
  const parameters = (message: string) =>
    [...message.matchAll(/\{(\w+)\}/g)].map(match => match[1]).sort()
  for (const key of Object.keys(en) as (keyof typeof en)[]) {
    expect(zhCN[key].trim(), key).not.toBe('')
    expect(parameters(zhCN[key]), key).toEqual(parameters(en[key]))
    const values = Object.fromEntries(
      parameters(en[key]).map(name => [name, 'example'])
    )
    for (const language of ['en', 'zh-CN'] as const) {
      locale.value = language
      expect(t(key, values), key).not.toContain('{')
    }
  }
  locale.value = 'en'
})

test('formats dates, durations and errors in the selected language', () => {
  const timestamp = 1_700_000_000
  for (const language of ['en', 'zh-CN'] as const) {
    locale.value = language
    expect(formatDate(timestamp)).toBe(
      new Date(timestamp * 1000).toLocaleString(language)
    )
    expect(formatDate(timestamp, true)).toBe(
      new Date(timestamp * 1000).toLocaleTimeString(language, {
        hour: '2-digit',
        minute: '2-digit',
      })
    )
  }
  expect(formatDuration(5)).toBe('5 秒')
  expect(formatDuration(120)).toBe('2 分钟')
  expect(formatDuration(3660)).toBe('1 小时 1 分钟')
  expect(
    errorText(new DOMException('Permission denied', 'NotAllowedError'))
  ).toBe('摄像头或麦克风权限被拒绝。')
  expect(errorText(new Error('forbidden'))).toBe('无权执行此操作')
  locale.value = 'en'
  expect(formatDuration(3660)).toBe('1h 1m')
  expect(
    errorText(
      new Error('Virtual background startup timed out. Please try again.')
    )
  ).toContain('timed out')
})

for (const viewport of [
  { name: 'desktop', width: 1280, height: 800 },
  { name: 'mobile', width: 320, height: 700 },
]) {
  test(`switches immediately and persists the language on ${viewport.name}`, async ({
    page,
  }) => {
    await page.setViewportSize(viewport)
    await page.goto('/')
    // English is the default even when the browser prefers Chinese.
    await expect(page.getByTestId('new-meeting')).toHaveText('New Meeting')
    await openSettings(page)
    await expect(page.getByTestId('language-select')).toHaveValue('en')
    await page.getByTestId('language-select').selectOption('zh-CN')
    await expect(page.getByTestId('settings-close')).toHaveAttribute(
      'aria-label',
      '关闭设置'
    )
    await expect(page.getByTestId('new-meeting')).toHaveText('新建会议')
    await expect
      .poll(() => page.evaluate(() => document.documentElement.lang))
      .toBe('zh-CN')

    await page.getByTestId('settings-tab-media').click()
    await expect(page.getByTestId('virtual-background-studio')).toContainText(
      '明亮影棚'
    )
    await expect(page.getByTestId('virtual-background-studio')).toHaveAttribute(
      'aria-label',
      '使用明亮影棚虚拟背景'
    )
    await expect
      .poll(() =>
        page
          .getByTestId('settings-content')
          .evaluate(el => el.scrollWidth <= el.clientWidth)
      )
      .toBe(true)
    await page.getByTestId('settings-tab-advanced').click()
    await expect(page.getByTestId('settings-content')).toContainText('本地存储')
    await page.getByTestId('settings-close').click()

    await page.reload()
    await expect(page.getByTestId('new-meeting')).toHaveText('新建会议')
    await openSettings(page)
    await expect(page.getByTestId('language-select')).toHaveValue('zh-CN')
    await page.getByTestId('language-select').selectOption('en')
    await expect(page.getByTestId('new-meeting')).toHaveText('New Meeting')
    await expect
      .poll(() => page.evaluate(() => document.documentElement.lang))
      .toBe('en')
  })
}

for (const stored of [
  {
    name: 'legacy English',
    raw: JSON.stringify({ language: 'English', theme: 'light' }),
    language: 'en',
  },
  {
    name: 'legacy persist envelope',
    raw: JSON.stringify({ state: { language: 'English', theme: 'light' } }),
    language: 'en',
  },
  {
    name: 'unsupported locale',
    raw: JSON.stringify({ language: 'fr', theme: 'light' }),
    language: 'en',
  },
  {
    name: 'saved Chinese',
    raw: JSON.stringify({ language: 'zh-CN', theme: 'light' }),
    language: 'zh-CN',
  },
  { name: 'corrupt storage', raw: '{invalid', language: 'en' },
]) {
  test(`loads ${stored.name} settings`, async ({ page }) => {
    await page.goto('/')
    await page.evaluate(
      raw => localStorage.setItem('setting-storage', raw),
      stored.raw
    )
    await page.reload()
    await openSettings(page)
    await expect(page.getByTestId('language-select')).toHaveValue(
      stored.language
    )
    await expect(page.getByTestId('theme-select')).toHaveValue(
      stored.name === 'corrupt storage' ? 'dark' : 'light'
    )
    await expect
      .poll(() =>
        page.evaluate(
          () =>
            JSON.parse(localStorage.getItem('setting-storage') || '{}').language
        )
      )
      .toBe(stored.language)
  })
}

test('localizes admin errors and preserves the locale across views', async ({
  page,
}) => {
  await page.goto('/admin')
  await page.getByTestId('language-select').selectOption('zh-CN')
  await expect(page.getByTestId('admin-username')).toHaveAttribute(
    'placeholder',
    '用户名'
  )
  await page.getByTestId('admin-username').fill(ADMIN_USER)
  await page.getByTestId('admin-password').fill('wrong-password')
  await page.getByTestId('admin-sign-in').click()
  await expect(page.getByTestId('admin-login-error')).toHaveText(
    '用户名或密码错误'
  )
  // A visible error also updates when the language changes.
  await page.getByTestId('language-select').selectOption('en')
  await expect(page.getByTestId('admin-login-error')).toHaveText(
    'Invalid username or password'
  )
  await page.getByTestId('language-select').selectOption('zh-CN')
  await page.getByTestId('admin-password').fill(ADMIN_PASSWORD)
  await page.getByTestId('admin-sign-in').click()
  await expect(page.getByTestId('admin-sign-out')).toHaveText('退出登录')
  await page.goto('/')
  await expect(page.getByTestId('new-meeting')).toHaveText('新建会议')
})

test('keeps video and user content working between Chinese and English participants', async ({
  page,
  browser,
}) => {
  test.setTimeout(120_000)
  await page.goto('/')
  await openSettings(page)
  await page.getByTestId('language-select').selectOption('zh-CN')
  await page.getByTestId('settings-close').click()
  const roomId = await createMeeting(page)
  await joinRoom(page, 'Alice')
  await expectVideoPlaying(page.getByTestId('video-self'))

  const bob = await browser.newPage()
  try {
    await joinMeetingFromWelcome(bob, roomId)
    await joinRoom(bob, 'Bob')
    await expectVideoPlaying(page.getByTestId('video-remote'))
    await expectVideoPlaying(bob.getByTestId('video-remote'))
    await expect(page.getByTestId('members-toggle')).toHaveAttribute(
      'aria-label',
      '成员'
    )
    await expect(bob.getByTestId('members-toggle')).toHaveAttribute(
      'aria-label',
      'Members'
    )
    await page.getByTestId('chat-toggle').click()
    await page.getByTestId('chat-input').fill('Hello 世界')
    await page.getByTestId('chat-send').click()
    await expect(page.getByTestId('chat-message')).toHaveText('Hello 世界')
    await bob.getByTestId('chat-toggle').click()
    await expect(bob.getByTestId('chat-message')).toHaveText('Hello 世界')
    await expect(bob.getByTestId('chat-send')).toHaveText('Send')
  } finally {
    await bob.context().close()
  }
})
