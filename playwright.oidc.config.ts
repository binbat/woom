import { defineConfig, devices } from '@playwright/test'
import { createTestDatabase } from './tests/database'

await createTestDatabase()

const woomURL = process.env.E2E_OIDC_BASE_URL || 'http://localhost:4100'
const oidcURL = process.env.E2E_OIDC_ISSUER || 'http://localhost:4101'
const woomPort = new URL(woomURL).port || '4100'
const oidcPort = new URL(oidcURL).port || '4101'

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
        PORT: woomPort,
        DATABASE_URL:
          process.env.E2E_DATABASE_URL ||
          'postgresql://woom:woom@localhost:5432/woom',
        LIVEMAN_URL:
          process.env.E2E_LIVE777_URL ||
          process.env.LIVEMAN_URL ||
          'http://localhost:7777',
        WOOM_AI_GATEWAY_URL: 'http://localhost:6005',
        WOOM_AI_GATEWAY_TOKEN:
          'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        SECRET: 'e2e-oidc-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        WOOM_OIDC_ISSUER: oidcURL,
        WOOM_OIDC_CLIENT_ID: 'woom',
        WOOM_OIDC_CLIENT_SECRET: 'woom-dev-oidc-secret',
        WOOM_PUBLIC_URL: woomURL,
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
        WOOM_AI_GATEWAY_URL: 'http://localhost:6005',
        WOOM_AI_GATEWAY_TOKEN:
          'e2e-ai-gateway-9f6c2a84d17b43e0a5c98f21e6d04b7a',
        SECRET: 'e2e-oidc-9f6c2a84d17b43e0a5c98f21e6d04b7a',
      },
    },
  ],
})
