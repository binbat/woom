import { fileURLToPath } from 'node:url'
import { defineConfig, devices } from '@playwright/test'

const configuredBaseURL = process.env.E2E_ONLINE_BASE_URL
if (!configuredBaseURL) {
  throw new Error(
    'E2E_ONLINE_BASE_URL must be set when running the online regression suite'
  )
}

let parsed: URL
try {
  parsed = new URL(configuredBaseURL)
} catch {
  throw new Error(
    'E2E_ONLINE_BASE_URL must be an absolute HTTPS URL without credentials, path, query or fragment (HTTP is allowed only for localhost)'
  )
}
if (
  parsed.username ||
  parsed.password ||
  parsed.pathname !== '/' ||
  parsed.search ||
  parsed.hash
) {
  throw new Error(
    'E2E_ONLINE_BASE_URL cannot contain credentials, a subpath, query parameters or a fragment'
  )
}
const localTarget = ['localhost', '127.0.0.1', '[::1]'].includes(
  parsed.hostname
)
if (
  parsed.protocol !== 'https:' &&
  !(localTarget && parsed.protocol === 'http:')
) {
  throw new Error(
    'E2E_ONLINE_BASE_URL must use HTTPS (HTTP is allowed only for localhost)'
  )
}
const baseURL = parsed.origin

const chromiumArgs = [
  '--use-fake-device-for-media-stream',
  '--use-fake-ui-for-media-stream',
  `--use-file-for-fake-audio-capture=${fileURLToPath(new URL('./tests/fixtures/audio/online-asr.wav', import.meta.url))}`,
  '--autoplay-policy=no-user-gesture-required',
  ...(process.env.CI ? ['--no-sandbox', '--disable-dev-shm-usage'] : []),
]

export default defineConfig({
  testDir: './tests/online',
  testMatch: ['ai-*.spec.ts'],
  timeout: 240_000,
  expect: { timeout: 30_000 },
  forbidOnly: true,
  workers: 1,
  retries: 0,
  reporter: process.env.CI ? [['github'], ['html']] : [['list']],
  globalSetup: './tests/online/global-setup',
  use: {
    baseURL,
    screenshot: 'only-on-failure',
    video: 'retain-on-failure',
    launchOptions: { args: chromiumArgs },
  },
  projects: [
    {
      name: 'online-chromium',
      use: { ...devices['Desktop Chrome'], channel: 'chromium' },
    },
  ],
})
