import {
  compile,
  createCoreContext,
  registerMessageCompiler,
  translate,
} from '@intlify/core-base'
import { ref } from 'vue'
import en from '../locales/en.json' with { type: 'json' }
import zhCN from '../locales/zh-CN.json' with { type: 'json' }

export type Locale = 'en' | 'zh-CN'
export type MessageKey = keyof typeof en

// Keep both dictionaries complete as new UI copy is added.
const chinese: Record<MessageKey, string> = zhCN

export const languageOptions: { value: Locale; label: string }[] = [
  { value: 'en', label: 'English' },
  { value: 'zh-CN', label: '简体中文' },
]

export function normalizeLocale(value: unknown): Locale {
  return value === 'zh-CN' ? 'zh-CN' : 'en'
}

export const locale = ref<Locale>('en')

// Intlify supplies the same message syntax as Vue I18n without its Vue 3.6 types.
registerMessageCompiler(compile)

const context = createCoreContext({
  locale: 'en',
  fallbackLocale: 'en',
  messages: { en, 'zh-CN': chinese },
})

export function t(
  key: MessageKey,
  values: Record<string, string | number> = {}
) {
  context.locale = locale.value
  return String(translate(context, key, values))
}

export function formatDate(seconds: number, timeOnly = false) {
  const date = new Date(seconds * 1000)
  return timeOnly
    ? date.toLocaleTimeString(locale.value, {
        hour: '2-digit',
        minute: '2-digit',
      })
    : date.toLocaleString(locale.value)
}

export function formatDuration(seconds: number) {
  const secs = Math.max(0, seconds)
  const minutes = Math.round(secs / 60)
  if (minutes < 1) return t('duration_seconds', { seconds: secs })
  if (minutes < 60) return t('duration_minutes', { minutes })
  return t('duration_hours', {
    hours: Math.floor(minutes / 60),
    minutes: minutes % 60,
  })
}

const knownErrors: Record<string, MessageKey> = {
  'cannot remove yourself': 'cannot_remove_yourself',
  'No video track available': 'video_unavailable',
  'The camera is no longer available': 'camera_gone',
  'No camera available for virtual background': 'camera_unavailable',
  'Unable to load virtual background': 'background_load_failed',
  'Virtual background processing failed': 'background_processing_failed',
  'Virtual background is not available on this device':
    'background_unavailable',
  'Virtual background startup timed out. Please try again.':
    'background_timeout',
  'Playback failed': 'playback_failed',
  'Audio only': 'audio_only',
  'All their media are disabled': 'all_their_media_disabled',
  'All your media are disabled': 'all_your_media_disabled',
  'wrong password': 'wrong_password',
  'room is locked': 'room_locked',
  'room not found': 'room_not_found',
  'not an active participant': 'not_participant',
  forbidden: 'forbidden',
  'no ongoing meeting': 'meeting_not_found',
  'invalid token': 'invalid_token',
  'Invalid username or password': 'invalid_credentials',
  'Recording is not available on this server': 'recording_unavailable',
  'Unable to change the virtual background. Please try again.':
    'background_change_failed',
}

// Keep original errors for diagnostics; render a localized message at the UI boundary.
export function errorText(error: unknown) {
  const message = error instanceof Error ? error.message : String(error)
  const key = knownErrors[message]
  if (key) return t(key)
  if (error instanceof DOMException) {
    if (error.name === 'NotAllowedError') return t('permission_denied')
    if (error.name === 'NotFoundError') return t('device_not_found')
    if (error.name === 'NotReadableError') return t('device_unavailable')
  }
  if (error instanceof TypeError) return t('network_error')
  return t('request_failed')
}
