import { createApp } from 'vue'

import '@unocss/reset/tailwind-compat.css'
import 'virtual:uno.css'

import App from './app.vue'
import './index.css'
import './lib/log'
import { syncStorageVersion } from './lib/version'
import { initSetting } from './store/setting'

// PWA: installable app shell (production only; dev proxies would fight the SW cache)
if (import.meta.env.PROD && 'serviceWorker' in navigator) {
  if (document.readyState === 'complete') {
    void navigator.serviceWorker.register('/sw.js')
  } else {
    window.addEventListener('load', () => {
      void navigator.serviceWorker.register('/sw.js')
    })
  }
}

await syncStorageVersion()
initSetting()
createApp(App).mount('#root')
