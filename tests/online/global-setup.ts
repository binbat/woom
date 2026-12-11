import type { FullConfig } from '@playwright/test'

const WAIT_TIMEOUT = 60_000

const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms))

export default async function globalSetup(config: FullConfig) {
  const baseURL = config.projects[0]?.use.baseURL
  if (typeof baseURL !== 'string' || !baseURL) {
    throw new Error('Online test base URL is not configured')
  }

  const start = Date.now()
  let lastError = 'unknown error'
  while (Date.now() - start < WAIT_TIMEOUT) {
    try {
      const response = await fetch(new URL('/', baseURL))
      if (response.ok) {
        console.log(`[online-e2e] WOOM (${baseURL}) is reachable`)
        return
      }
      lastError = `home page returned HTTP ${response.status}`
    } catch (error) {
      lastError = error instanceof Error ? error.message : String(error)
    }
    await sleep(1_000)
  }

  throw new Error(
    `[online-e2e] WOOM (${baseURL}) is not reachable: ${lastError}`
  )
}
