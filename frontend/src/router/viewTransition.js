// Route changes through the browser's View Transitions API, where it
// exists (Chromium today; Safari and Firefox without it simply keep the
// CSS `page` transition - see styles/motion.css). Installed once from
// src/main.ts on the client.
//
// The browser takes a picture of the page, we let the navigation run,
// it takes another, and it animates between the two: a real cross-fade
// that also keeps whatever stayed on screen (the sidebar, the mini
// player) steady instead of flashing it. Where it is available it
// REPLACES the JS page transition, so the two never run at once (the
// CSS turns the `page-*` classes off while `data-view-transition` is
// set on <html>).
import { nextTick } from 'vue'

function prefersReducedMotion() {
  return (
    typeof window !== 'undefined' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  )
}

// The key a route is shown under: tabs of one page (Queue, Monitor) share
// a `viewKey`, and opening ?np=1 or a settings section keeps the path. A
// change of key, and only that, is a real page change worth animating -
// a query-only change must not dissolve the page into itself.
function viewKeyOf(route) {
  return route.meta.viewKey || route.path
}

/**
 * Wrap route changes in `document.startViewTransition` when the browser
 * has it and the person hasn't asked for less motion. A no-op otherwise
 * (the CSS `page` transition then covers the change, as before).
 */
export function installViewTransitions(router) {
  if (typeof document === 'undefined' || !document.startViewTransition) return
  if (prefersReducedMotion()) return

  // Tells the CSS the JS page transition is not needed here.
  document.documentElement.dataset.viewTransition = 'on'

  router.beforeResolve((to, from) => {
    if (viewKeyOf(to) === viewKeyOf(from)) return true

    return new Promise((resolve) => {
      document.startViewTransition(() => {
        // Let this navigation through; the browser snapshots the new
        // page once the update callback's promise settles. Vue renders
        // in a microtask, before the browser's next frame, so the new
        // page is on screen by then - `nextTick` just makes that sure.
        resolve(true)
        return nextTick()
      })
    })
  })
}
