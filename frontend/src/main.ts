import { ViteSSG } from 'vite-ssg'
import App from './App.vue'
import { routerOptions } from './router/index'
import { localeReady } from './i18n'

import './index.css'
import './styles/pwa.css'
import './model/theme'

import { setupPwa } from './pwa'
import { installViewTransitions } from './router/viewTransition'

// The Vite SSG entry: vite-ssg builds the router from `routerOptions`
// (memory history while prerendering in Node, web history in the
// browser), then mounts once `fn` resolves.
//
// `useHead: false`: the app declares its own <head> in index.html and
// never uses a head manager at runtime. Left on, vite-ssg installs one
// whose built-in viewport meta (`width=device-width, initial-scale=1`)
// would replace the template's while prerendering - so the served shell
// would lose `viewport-fit=cover, maximum-scale=1, user-scalable=no`,
// and an installed app could pinch-zoom or auto-zoom a tapped input.
// With the manager off the prerendered HTML keeps index.html's head
// verbatim (see the viewport meta there).
//
// In the browser the mount waits for the saved language, so the first
// paint is already in it (English if it can't be fetched) - the same
// behaviour the app had before (see src/i18n/index.js).
export const createApp = ViteSSG(
  App,
  routerOptions,
  async ({ isClient, router }) => {
    if (!isClient) return
    await localeReady
    setupPwa()
    // Native View Transitions for route changes where the browser has
    // them (see router/viewTransition.js).
    installViewTransitions(router)
  },
  { useHead: false }
)

// Which routes are prerendered to static HTML at build time. Only the app
// shell (`/`): everything else is behind a sign-in or an id, so it stays
// client-only and is served by the SPA fallback (the shell hydrates into
// it). vite-ssg reads this from the server entry (see its build).
export const includedRoutes = () => ['/']
