// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { createApp } from 'vue'
import { createPinia } from 'pinia'
import './style.css'
import App from './App.vue'
import { router } from './router'
import { captureGlobalErrors } from './utils/clientLog'

// Uncaught errors land in the Activity page's Browser logs tab too. Installed
// once for the life of the page, so the returned remover is not needed.
captureGlobalErrors(window)

createApp(App).use(createPinia()).use(router).mount('#app')

if ('serviceWorker' in navigator) {
  navigator.serviceWorker.register('/sw.js').catch(() => undefined)
}
