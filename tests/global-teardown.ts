import { dropTestDatabase } from './database'

export default async function globalTeardown() {
  if (process.env.E2E_KEEP_DATABASE === 'true') return
  await dropTestDatabase()
}
