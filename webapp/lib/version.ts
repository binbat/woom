const VersionKey = 'woom-version'
const VersionCheckStateKey = 'woom-version-check-state'
const IdentityKeys = ['token', 'stream']

export async function syncStorageVersion(): Promise<void> {
  try {
    if (
      localStorage.getItem(VersionKey) === null &&
      localStorage.getItem(VersionCheckStateKey) === null
    ) {
      const hasPreVersionIdentity = IdentityKeys.some(
        key => localStorage.getItem(key) !== null
      )
      localStorage.setItem(
        VersionCheckStateKey,
        hasPreVersionIdentity ? 'clear' : 'preserve'
      )
    }

    const res = await fetch('/api/version', {
      cache: 'no-store',
      signal: AbortSignal.timeout(3000),
    })
    if (!res.ok) return
    const data = (await res.json()) as { version?: unknown }
    if (typeof data.version !== 'string' || !data.version) return
    if (localStorage.getItem(VersionKey) !== data.version) {
      if (localStorage.getItem(VersionCheckStateKey) !== 'preserve') {
        localStorage.clear()
      }
      localStorage.setItem(VersionKey, data.version)
    }
    localStorage.removeItem(VersionCheckStateKey)
  } catch {
    // Offline PWA launches and storage-restricted browsers remain usable.
  }
}
