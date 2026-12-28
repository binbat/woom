import { defineConfig, devices } from '@playwright/test'
import { createTestDatabase } from './tests/database'

await createTestDatabase()

const baseURL = process.env.E2E_BASE_URL || 'http://localhost:4000'
const e2ePort =
  new URL(baseURL).port ||
  (new URL(baseURL).protocol === 'https:' ? '443' : '80')
const databaseUrl =
  process.env.E2E_DATABASE_URL || 'postgresql://woom:woom@localhost:5432/woom'
const livemanUrl =
  process.env.E2E_LIVE777_URL ||
  process.env.E2E_LIVEMAN_URL ||
  'http://localhost:7777'
const aiUrl = process.env.E2E_AI_URL || 'http://localhost:6005'
const aiToken = 'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a'
const secret = 'e2e-9f6c2a84d17b43e0a5c98f21e6d04b7a'
const captionToken = 'e2e-caption-9f6c2a84d17b43e0a5c98f21e6d04b7a'
const agentToken = 'e2e-agent-9f6c2a84d17b43e0a5c98f21e6d04b7a'
const commonEnv = {
  WOOM__DATABASE__URL: databaseUrl,
  WOOM__LIVEMAN__URL: livemanUrl,
  WOOM__AI__URL: aiUrl,
  WOOM__AI__TOKEN: aiToken,
  WOOM__AUTH__SECRET: secret,
  WOOM__AUTH__AGENT_TOKEN: agentToken,
  WOOM__AUTH__CAPTION_TOKEN: captionToken,
  WOOM__API__PUBLIC_URL: baseURL,
  WOOM__ADMIN__USER: 'admin',
  WOOM__ADMIN__PASSWORD: 'e2e-admin-9f6c2a84d17b43e0a5c98f21e6d04b7a',
  WOOM__EVENTS__CABLE: process.env.E2E_EVENTS_CABLE ?? 'false',
}

// WebRTC flags learned from https://github.com/binbat/live777 browser tests:
// fake media devices + auto-accept permission + autoplay without gesture.
// Full Chromium ("new headless", channel: 'chromium') is used instead of the
// headless shell for complete WebRTC support.
const chromiumArgs = [
  '--use-fake-device-for-media-stream',
  '--use-fake-ui-for-media-stream',
  '--autoplay-policy=no-user-gesture-required',
  ...(process.env.CI ? ['--no-sandbox', '--disable-dev-shm-usage'] : []),
]

export default defineConfig({
  testDir: './tests',
  testIgnore: ['webrtc/**', 'online/**', 'oidc/**'],
  globalSetup: './tests/global-setup',
  globalTeardown: './tests/global-teardown',
  timeout: 60_000,
  expect: { timeout: 15_000 },
  forbidOnly: true,
  workers: 1,
  retries: 0,
  reporter: process.env.CI ? [['github'], ['html']] : [['list']],
  use: {
    baseURL,
    trace: 'retain-on-failure',
  },
  projects: [
    {
      name: 'chromium',
      use: {
        ...devices['Desktop Chrome'],
        channel: 'chromium',
        launchOptions: { args: chromiumArgs },
      },
    },
    ...(process.env.E2E_FIREFOX
      ? [
          {
            name: 'firefox',
            use: {
              ...devices['Desktop Firefox'],
              launchOptions: {
                firefoxUserPrefs: {
                  'media.navigator.streams.fake': true,
                  'media.navigator.permission.disabled': true,
                  'media.autoplay.default': 0,
                  'media.autoplay.blocking_policy': 0,
                  'media.autoplay.block-webaudio': false,
                },
              },
            },
          },
        ]
      : []),
  ],
  webServer: [
    {
      command: './target/release/woom-api',
      url: baseURL,
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        ...commonEnv,
        WOOM__API__LISTEN: `0.0.0.0:${e2ePort}`,
        WOOM__AUTH__LOG_READ_TOKEN:
          'e2e-log-reader-9f6c2a84d17b43e0a5c98f21e6d04b7a',
      },
    },
    {
      command: './target/release/woom-ai',
      url: 'http://localhost:6005/health',
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        WOOM__AI__LISTEN: '127.0.0.1:6005',
        WOOM__DATABASE__URL: databaseUrl,
        WOOM__AI__TOKEN: aiToken,
      },
    },
    {
      command: './target/release/woom-worker',
      url: 'http://localhost:4002/health/ready',
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        ...commonEnv,
        WOOM__WORKER__LISTEN: '0.0.0.0:4002',
      },
    },
  ],
})
