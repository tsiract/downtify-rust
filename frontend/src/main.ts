import { ViteSSG } from 'vite-ssg'
import App from './App.vue'
import { routerOptions } from './router/index'
import { localeReady } from './i18n'

import './index.css'
import './styles/pwa.css'
import './model/theme'

import { setupPwa } from './pwa'

// The Vite SSG entry: vite-ssg builds the router from `routerOptions`
// (memory history while prerendering in Node, web history in the
// browser), then mounts once `fn` resolves.
//
// In the browser the mount waits for the saved language, so the first
// paint is already in it (English if it can't be fetched) - the same
// behaviour the app had before (see src/i18n/index.js).
export const createApp = ViteSSG(App, routerOptions, async ({ isClient }) => {
  if (!isClient) return
  await localeReady
  setupPwa()
})

// Which routes are prerendered to static HTML at build time. Only the app
// shell (`/`): everything else is behind a sign-in or an id, so it stays
// client-only and is served by the SPA fallback (the shell hydrates into
// it). vite-ssg reads this from the server entry (see its build).
export const includedRoutes = () => ['/']
