import { randomUUID } from 'node:crypto'
import { Client } from 'pg'

function adminDatabaseUrl(): string {
  const url = new URL(
    process.env.E2E_DATABASE_URL ||
      process.env.WOOM_TEST_DATABASE_URL ||
      'postgresql://woom:woom@localhost:5432/woom'
  )
  url.pathname = '/postgres'
  return url.href
}

export function prepareTestDatabaseUrl() {
  if (process.env.E2E_DATABASE_URL?.includes('/woom_e2e_')) return
  const name = `woom_e2e_${Date.now()}_${randomUUID().replaceAll('-', '')}`
  const url = new URL(adminDatabaseUrl())
  url.pathname = `/${name}`
  process.env.E2E_DATABASE_URL = url.href
}

export async function createTestDatabase() {
  prepareTestDatabaseUrl()
  const raw = process.env.E2E_DATABASE_URL
  if (!raw) throw new Error('E2E_DATABASE_URL was not initialized')
  const name = new URL(raw).pathname.slice(1)
  const client = new Client({ connectionString: adminDatabaseUrl() })
  await client.connect()
  try {
    const existing = await client.query(
      'SELECT 1 FROM pg_database WHERE datname = $1',
      [name]
    )
    if (existing.rowCount === 0) {
      await client.query(`CREATE DATABASE "${name}"`)
    }
  } finally {
    await client.end()
  }
  console.log(`[e2e] isolated database: ${name}`)
}

export async function dropTestDatabase() {
  const raw = process.env.E2E_DATABASE_URL
  if (!raw) return
  const name = new URL(raw).pathname.slice(1)
  if (!name.startsWith('woom_e2e_')) return
  const client = new Client({ connectionString: adminDatabaseUrl() })
  await client.connect()
  try {
    await client.query(`DROP DATABASE IF EXISTS "${name}" WITH (FORCE)`)
  } finally {
    await client.end()
  }
}
