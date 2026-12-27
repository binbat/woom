import { defineConfig, devices } from '@playwright/test'
import { createTestDatabase } from './tests/database'

await createTestDatabase()

const woomURL = process.env.E2E_OIDC_BASE_URL || 'http://localhost:4100'
const oidcURL = process.env.E2E_OIDC_ISSUER || 'http://localhost:4101'
const woomPort = new URL(woomURL).port || '4100'
const oidcPort = new URL(oidcURL).port || '4101'
const databaseUrl =
  process.env.E2E_DATABASE_URL || 'postgresql://woom:woom@localhost:5432/woom'
const livemanUrl =
  process.env.E2E_LIVE777_URL ||
  process.env.E2E_LIVEMAN_URL ||
  'http://localhost:7777'
const aiToken = 'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a'
const secret = 'e2e-oidc-9f6c2a84d17b43e0a5c98f21e6d04b7a'
const commonEnv = {
  WOOM__DATABASE__URL: databaseUrl,
  WOOM__LIVEMAN__URL: livemanUrl,
  WOOM__AI__URL: 'http://localhost:6005',
  WOOM__AI__TOKEN: aiToken,
  WOOM__AUTH__SECRET: secret,
}

const chromiumArgs = [
  '--use-fake-device-for-media-stream',
  '--use-fake-ui-for-media-stream',
  '--autoplay-policy=no-user-gesture-required',
  ...(process.env.CI ? ['--no-sandbox', '--disable-dev-shm-usage'] : []),
]

export default defineConfig({
  testDir: './tests/oidc',
  globalSetup: './tests/global-setup',
  globalTeardown: './tests/global-teardown',
  timeout: 60_000,
  expect: { timeout: 15_000 },
  forbidOnly: true,
  workers: 1,
  retries: 0,
  outputDir: 'test-results/oidc',
  reporter: process.env.CI
    ? [
        ['github'],
        ['html', { outputFolder: 'playwright-report-oidc', open: 'never' }],
      ]
    : [['list']],
  use: {
    baseURL: woomURL,
    trace: 'retain-on-failure',
  },
  projects: [
    {
      name: 'oidc-chromium',
      use: {
        ...devices['Desktop Chrome'],
        channel: 'chromium',
        launchOptions: { args: chromiumArgs },
      },
    },
  ],
  webServer: [
    {
      command: './target/release/woom-dev-oidc',
      url: `${oidcURL}/healthz`,
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        DEV_OIDC_LISTEN: `127.0.0.1:${oidcPort}`,
        DEV_OIDC_ISSUER: oidcURL,
        DEV_OIDC_CLIENT_ID: 'woom',
        DEV_OIDC_CLIENT_SECRET: 'woom-dev-oidc-secret',
        DEV_OIDC_REDIRECT_URIS: `${woomURL}/auth/callback`,
      },
    },
    {
      command: './target/release/woom-api',
      url: `${woomURL}/auth/config`,
      reuseExistingServer: process.env.E2E_REUSE_SERVER === 'true',
      timeout: 30_000,
      env: {
        ...commonEnv,
        WOOM__API__LISTEN: `0.0.0.0:${woomPort}`,
        WOOM__API__PUBLIC_URL: woomURL,
        WOOM__OIDC__ISSUER: oidcURL,
        WOOM__OIDC__CLIENT_ID: 'woom',
        WOOM__OIDC__CLIENT_SECRET: 'woom-dev-oidc-secret',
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
