const VersionKey = 'woom-version'

try {
  if (localStorage.getItem(VersionKey) !== __WOOM_VERSION__) {
    localStorage.clear()
    localStorage.setItem(VersionKey, __WOOM_VERSION__)
  }
} catch {
  // The app remains usable when browser storage is unavailable.
}
