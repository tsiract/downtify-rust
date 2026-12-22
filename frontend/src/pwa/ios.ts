// iOS / standalone-PWA behaviour the viewport meta can't cover on its own.
//
// The viewport (`maximum-scale=1, user-scalable=no, viewport-fit=cover`)
// stops the zoom on paper, but Safari still honours two-finger pinches and
// its own `gesture*` events, and a stray multi-touch would zoom the whole
// app the way a browser tab does. These guards close that gap while
// leaving the gestures the app needs - a single finger scrolling or
// scrubbing the seek bar - untouched.

// Safari-only pinch/rotate gestures (never scroll, so always blocked).
const GESTURE_EVENTS = ['gesturestart', 'gesturechange', 'gestureend']

function blockGesture(event: Event): void {
  event.preventDefault()
}

// A pinch is two fingers; a scroll or a scrub is one. Only ever touch the
// multi-touch case, so vertical scrolling and the seek bar keep working.
function blockMultiTouch(event: Event): void {
  if ((event as TouchEvent).touches.length > 1) event.preventDefault()
}

/**
 * Install the iOS gesture guards. Returns a function that removes them
 * (not needed in the app: it installs them once for the page's lifetime).
 */
export function installIosGuards(): () => void {
  if (typeof window === 'undefined') return () => {}

  for (const name of GESTURE_EVENTS) {
    window.addEventListener(name, blockGesture, { passive: false })
  }
  // `passive: false`: a listener that calls preventDefault must say so.
  window.addEventListener('touchmove', blockMultiTouch, { passive: false })

  return () => {
    for (const name of GESTURE_EVENTS) {
      window.removeEventListener(name, blockGesture)
    }
    window.removeEventListener('touchmove', blockMultiTouch)
  }
}
