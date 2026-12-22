// Everything the app does differently once it runs as an installed app
// that a plain browser tab didn't need, in one place. Called once from the
// client entry (src/main.ts), after the saved language is on screen and
// only in the browser.
import { registerSW } from 'virtual:pwa-register'

import { installIosGuards } from './ios'
import { installAudioUnlock } from './audio-lock'
import { installMediaSession } from './media-session'

let installed = false

/**
 * Set up the PWA: register the service worker (precache + offline shell),
 * block the iOS pinch-zoom the viewport meta can't, unlock the audio on
 * the first touch, and keep the media session alive across a resume.
 */
export function setupPwa(): void {
  if (installed || typeof window === 'undefined') return
  installed = true

  installIosGuards()
  installAudioUnlock()
  installMediaSession()

  // `registerType: 'autoUpdate'` (vite.config.ts): the service worker
  // updates itself and reloads the page when a new build is waiting. Only
  // a real build has one to register.
  if (import.meta.env.PROD) registerSW({ immediate: true })
}
