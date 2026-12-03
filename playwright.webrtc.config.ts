import { defineConfig, devices } from '@playwright/test'

// Run the production WebRTC clients against browser-local peers. This suite
// exercises codec negotiation and fault recovery without Docker or a real SFU.
export default defineConfig({
  testDir: './tests/webrtc',
  timeout: 30_000,
  workers: 1,
  forbidOnly: true,
  outputDir: 'test-results/webrtc',
  use: {
    ...devices['Desktop Chrome'],
    channel: 'chromium',
    baseURL: 'http://localhost:5174',
    trace: 'retain-on-failure',
    launchOptions: {
      args: [
        '--use-fake-device-for-media-stream',
        '--use-fake-ui-for-media-stream',
        '--autoplay-policy=no-user-gesture-required',
        ...(process.env.CI ? ['--no-sandbox', '--disable-dev-shm-usage'] : []),
      ],
    },
  },
  webServer: {
    command: 'npm run dev -- --port 5174 --strictPort',
    url: 'http://localhost:5174',
    reuseExistingServer: false,
  },
})
