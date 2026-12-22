import { newUser, setApiToken } from './api'
import { getStorage, setStorage, setStorageStream } from './storage'

let loginTask: Promise<void> | undefined

const login = async () => {
  const user = getStorage()
  if (!user.token || !user.stream) {
    const res = await newUser()
    user.token = res.token
    user.stream = res.streamId
    setStorage(user)
  }

  setApiToken(user.token)
  if (user.stream) setStorageStream(user.stream)
}

export const ensureAuth = () => {
  loginTask ??= login().finally(() => {
    loginTask = undefined
  })
  return loginTask
}
