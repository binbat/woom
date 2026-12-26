import { ref } from 'vue'
import {
  ApiError,
  type AuthConfig,
  getAuthConfig,
  getOidcToken,
  logoutOidc,
  newUser,
  setApiToken,
} from './api'
import { delStorage, getStorage, setStorage, setStorageStream } from './storage'

interface JwtPayload {
  id?: string
  exp?: number
  oidc?: boolean
}

class AuthRedirectError extends Error {
  constructor() {
    super('Redirecting to OIDC sign-in')
    this.name = 'AuthRedirectError'
  }
}

export const isAuthRedirectError = (error: unknown): boolean =>
  error instanceof AuthRedirectError

export const authState = ref({
  oidcRequired: false,
  authenticated: false,
  userId: '',
  profileName: '',
  ready: false,
})

let authConfigTask: Promise<AuthConfig> | undefined
let cachedAuthConfig: AuthConfig | undefined
let loginTask: Promise<void> | undefined
let oidcSessionRefreshed = false
let refreshTimer: number | undefined

const decodeJwtPayload = (token: string): JwtPayload | null => {
  const parts = token.split('.')
  if (parts.length !== 3) return null
  try {
    const base64 = parts[1].replace(/-/g, '+').replace(/_/g, '/')
    const padded = base64.padEnd(Math.ceil(base64.length / 4) * 4, '=')
    return JSON.parse(atob(padded)) as JwtPayload
  } catch {
    return null
  }
}

const isTokenFresh = (token: string, minRemainingSecs = 60): boolean => {
  const payload = decodeJwtPayload(token)
  if (!payload?.exp) return false
  return payload.exp - Date.now() / 1000 > minRemainingSecs
}

const clearRefreshTimer = () => {
  if (refreshTimer !== undefined) {
    window.clearTimeout(refreshTimer)
    refreshTimer = undefined
  }
}

const clearStoredIdentity = () => {
  const meeting = getStorage().meeting
  delStorage()
  if (meeting) setStorage({ meeting })
  setApiToken('')
}

const applyOidcToken = (res: {
  token: string
  userId: string
  streamId: string
  name: string
  expiresIn: number
}) => {
  setStorage({ token: res.token, stream: res.streamId })
  setApiToken(res.token)
  oidcSessionRefreshed = true
  authState.value = {
    oidcRequired: true,
    authenticated: true,
    userId: res.userId,
    profileName: res.name || '',
    ready: true,
  }
  scheduleRefresh(res.expiresIn)
}

const scheduleRefresh = (expiresIn: number) => {
  clearRefreshTimer()
  const delayMs = Math.max(30, expiresIn - 60) * 1000
  refreshTimer = window.setTimeout(() => {
    void (async () => {
      try {
        const next = await getOidcToken()
        applyOidcToken(next)
      } catch (error) {
        if (error instanceof ApiError && error.status === 401) {
          oidcSessionRefreshed = false
          clearStoredIdentity()
          authState.value = {
            oidcRequired: true,
            authenticated: false,
            userId: '',
            profileName: '',
            ready: true,
          }
        }
      }
    })()
  }, delayMs)
}

export const loadAuthConfig = async (): Promise<AuthConfig> => {
  if (cachedAuthConfig) return cachedAuthConfig
  authConfigTask ??= getAuthConfig()
    .then(cfg => {
      cachedAuthConfig = cfg
      authState.value.oidcRequired = cfg.required
      return cfg
    })
    .finally(() => {
      authConfigTask = undefined
    })
  return authConfigTask
}

export const signIn = (returnTo?: string) => {
  const target =
    returnTo?.startsWith('/') && !returnTo.startsWith('//')
      ? returnTo
      : `${window.location.pathname}${window.location.search}`
  window.location.assign(`/auth/login?return_to=${encodeURIComponent(target)}`)
}

export const signOut = async () => {
  clearRefreshTimer()
  oidcSessionRefreshed = false
  try {
    await logoutOidc()
  } finally {
    clearStoredIdentity()
    authState.value = {
      ...authState.value,
      authenticated: false,
      userId: '',
      profileName: '',
      ready: true,
    }
  }
}

export const probeAuthStatus = async (): Promise<void> => {
  let cfg: AuthConfig
  try {
    cfg = await loadAuthConfig()
  } catch {
    // Offline PWA launch or temporary failure: do not poison Welcome or cache.
    authState.value.ready = true
    return
  }
  const user = getStorage()
  if (!cfg.required) {
    const payload = user.token ? decodeJwtPayload(user.token) : null
    const validAnon = !!user.token && !!user.stream && payload?.oidc !== true
    authState.value = {
      oidcRequired: false,
      authenticated: validAnon,
      userId: validAnon ? user.stream || '' : '',
      profileName: '',
      ready: true,
    }
    return
  }
  try {
    const res = await getOidcToken()
    applyOidcToken(res)
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      oidcSessionRefreshed = false
      if (user.token || user.stream) clearStoredIdentity()
      authState.value = {
        oidcRequired: true,
        authenticated: false,
        userId: '',
        profileName: '',
        ready: true,
      }
      return
    }
    authState.value.ready = true
  }
}

const login = async (returnTo?: string) => {
  const cfg = await loadAuthConfig()
  const user = getStorage()
  if (!cfg.required) {
    const payload = user.token ? decodeJwtPayload(user.token) : null
    if (!user.token || !user.stream || payload?.oidc === true) {
      const res = await newUser()
      user.token = res.token
      user.stream = res.streamId
      setStorage(user)
    }
    setApiToken(user.token)
    if (user.stream) setStorageStream(user.stream)
    authState.value = {
      oidcRequired: false,
      authenticated: true,
      userId: user.stream || '',
      profileName: '',
      ready: true,
    }
    return
  }

  const payload = user.token ? decodeJwtPayload(user.token) : null
  if (
    oidcSessionRefreshed &&
    user.token &&
    user.stream &&
    payload?.oidc === true &&
    isTokenFresh(user.token)
  ) {
    setApiToken(user.token)
    setStorageStream(user.stream)
    return
  }

  try {
    const res = await getOidcToken()
    applyOidcToken(res)
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      oidcSessionRefreshed = false
      clearStoredIdentity()
      authState.value = {
        oidcRequired: true,
        authenticated: false,
        userId: '',
        profileName: '',
        ready: true,
      }
      signIn(returnTo)
      throw new AuthRedirectError()
    }
    throw error
  }
}

export const ensureAuth = (returnTo?: string) => {
  loginTask ??= login(returnTo).finally(() => {
    loginTask = undefined
  })
  return loginTask
}
