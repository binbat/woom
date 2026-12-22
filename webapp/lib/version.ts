const VersionKey = 'woom-version'

export async function syncStorageVersion(): Promise<void> {
  try {
    const res = await fetch('/api/version', {
      cache: 'no-store',
      signal: AbortSignal.timeout(3000),
    })
    if (!res.ok) return
    const data = (await res.json()) as { version?: unknown }
    if (typeof data.version !== 'string' || !data.version) return
    if (localStorage.getItem(VersionKey) !== data.version) {
      localStorage.clear()
      localStorage.setItem(VersionKey, data.version)
    }
  } catch {
    // Offline PWA launches and storage-restricted browsers remain usable.
  }
}
