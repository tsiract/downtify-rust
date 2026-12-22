// Let the shared <audio> element play later without a touch of its own.
//
// Installed app or not, a browser refuses a sound it wasn't asked for. The
// player can be told to start by another device (synchronized playback,
// model/sync.js), and in a standalone PWA the autoplay rules are stricter
// still, so the first touch of the page always unlocks the element while
// nothing is audible. This mirrors what model/sync.js does while in a
// group, but is installed for everyone (see src/main.ts).
import { onFirstGesture } from '/src/lib/audioUnlock'
import { usePlayer } from '/src/model/player'

/**
 * Unlock the player's audio on the first user gesture. Returns a function
 * that removes the listeners early.
 */
export function installAudioUnlock(): () => void {
  if (typeof window === 'undefined') return () => {}
  return onFirstGesture(() => {
    usePlayer().unlockAudio?.()
  })
}
