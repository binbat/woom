import type { FullConfig } from '@playwright/test'

const WAIT_TIMEOUT = 60_000
const EXPECTED_COMMIT =
  process.env.E2E_ONLINE_EXPECTED_COMMIT?.trim() || undefined

const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms))

export default async function globalSetup(config: FullConfig) {
  const baseURL = config.projects[0]?.use.baseURL
  if (typeof baseURL !== 'string' || !baseURL) {
    throw new Error('Online test base URL is not configured')
  }

  const healthURL = new URL('/healthz', baseURL)
  const start = Date.now()
  let lastError = 'unknown error'
  while (Date.now() - start < WAIT_TIMEOUT) {
    try {
      const response = await fetch(new URL('/', baseURL))
      if (!response.ok) {
        lastError = `home page returned HTTP ${response.status}`
      } else {
        const health = await fetch(healthURL)
        if (health.status === 404 && !EXPECTED_COMMIT) {
          console.warn(
            `[online-e2e] WOOM (${baseURL}) has no /healthz endpoint; continuing with the home page check`
          )
          return
        }
        if (health.ok) {
          const body = (await health.json()) as {
            status?: string
            version?: string
            commit?: string
          }
          if (
            body.status === 'ok' &&
            typeof body.version === 'string' &&
            typeof body.commit === 'string' &&
            (!EXPECTED_COMMIT || body.commit === EXPECTED_COMMIT)
          ) {
            console.log(
              `[online-e2e] WOOM (${baseURL}) is healthy, version ${body.version}, commit ${body.commit}`
            )
            return
          }
          lastError = EXPECTED_COMMIT
            ? `health endpoint did not report deployed commit ${EXPECTED_COMMIT}`
            : 'health endpoint returned an invalid response'
        } else {
          lastError = `health endpoint returned HTTP ${health.status}`
        }
      }
    } catch (error) {
      lastError = error instanceof Error ? error.message : String(error)
    }
    await sleep(1_000)
  }

  throw new Error(
    `[online-e2e] WOOM (${baseURL}) is not reachable: ${lastError}`
  )
}
