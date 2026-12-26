import { defineConfig, devices } from '@playwright/test'
import { createTestDatabase } from './tests/database'

await createTestDatabase()

const baseURL = process.env.E2E_BASE_URL || 'http://localhost:4000'
const e2ePort =
  new URL(baseURL).port ||
  (new URL(baseURL).protocol === 'https:' ? '443' : '80')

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
  // WebRTC tests are timing sensitive; run serially for stability.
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
      // Release binaries serve webapp + API and meeting workers on one database.
      command: './target/release/woom-api',
      url: baseURL,
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        PORT: e2ePort,
        DATABASE_URL:
          process.env.E2E_DATABASE_URL ||
          'postgresql://woom:woom@localhost:5432/woom',
        LIVEMAN_URL:
          process.env.E2E_LIVE777_URL ||
          process.env.LIVEMAN_URL ||
          'http://localhost:7777',
        WOOM_AI_GATEWAY_URL:
          process.env.E2E_AI_GATEWAY_URL || 'http://localhost:6005',
        WOOM_AI_GATEWAY_TOKEN:
          'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        SECRET: 'e2e-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        LOG_READ_TOKEN: 'e2e-log-reader-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        CAPTION_TOKEN: 'e2e-caption-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        ADMIN_USER: 'admin',
        ADMIN_PASSWORD: 'e2e-admin-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        EVENTS_CABLE: process.env.EVENTS_CABLE ?? '',
      },
    },
    {
      command: './woom-ai-gateway/target/release/woom-ai-gateway',
      url: 'http://localhost:6005/health',
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        WOOM_AI_HOST: '127.0.0.1',
        WOOM_AI_PORT: '6005',
        DATABASE_URL:
          process.env.E2E_DATABASE_URL ||
          'postgresql://woom:woom@localhost:5432/woom',
        WOOM_AI_GATEWAY_TOKEN:
          'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a',
      },
    },
    {
      command: './target/release/woom-worker',
      url: 'http://localhost:4002/health/ready',
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        WOOM_WORKER_PORT: '4002',
        DATABASE_URL:
          process.env.E2E_DATABASE_URL ||
          'postgresql://woom:woom@localhost:5432/woom',
        LIVEMAN_URL:
          process.env.E2E_LIVE777_URL ||
          process.env.LIVEMAN_URL ||
          'http://localhost:7777',
        WOOM_AI_GATEWAY_URL:
          process.env.E2E_AI_GATEWAY_URL || 'http://localhost:6005',
        WOOM_AI_GATEWAY_TOKEN:
          'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        SECRET: 'e2e-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        CAPTION_TOKEN: 'e2e-caption-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        ADMIN_USER: 'admin',
        ADMIN_PASSWORD: 'e2e-admin-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        EVENTS_CABLE: process.env.EVENTS_CABLE ?? '',
      },
    },
  ],
})
