// Keep the OS media controls (lock screen, headset, keyboard media keys)
// right when the app comes back to the foreground.
//
// The metadata and the action handlers are owned by the player
// (model/player.js -> updateMediaSession); nothing is redone here. A
// backgrounded standalone PWA, though, comes back to a media session iOS
// has dropped, so the moment it is visible again the current track and
// play state are re-asserted.
import { usePlayer } from '/src/model/player'

/**
 * Re-assert the media session whenever the app becomes visible again.
 * Returns a function that removes the listener.
 */
export function installMediaSession(): () => void {
  if (typeof document === 'undefined' || typeof navigator === 'undefined') {
    return () => {}
  }
  if (!('mediaSession' in navigator)) return () => {}

  const player = usePlayer()
  function refresh(): void {
    if (document.visibilityState === 'visible') player.refreshMediaSession?.()
  }

  document.addEventListener('visibilitychange', refresh)
  return () => document.removeEventListener('visibilitychange', refresh)
}
