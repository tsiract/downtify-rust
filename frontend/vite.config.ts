import { fileURLToPath } from 'node:url'
import { type Plugin } from 'vite'
import { configDefaults, defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'
import { VitePWA } from 'vite-plugin-pwa'

import { appConfig } from './src/generated/app-config'

// The backend's own routes, proxied during `npm run dev` so the SPA can be
// developed against `make run` on :8000. The list lives in the shared
// config (config/downtify.config.json → src/generated/app-config.ts).
const BACKEND = process.env.DOWNTIFY_DEV_BACKEND || 'http://127.0.0.1:8000'
const { backendRoutes, pwa, app } = appConfig

// The projected karaoke window is its own page. vite-ssg owns the
// `index.html` entry (it adds it as `app` for both builds), so it is added
// only to the client build here - an explicit input would otherwise fight
// the SSR entry (`build.ssr`). See the plugin below.
function karaokeEntry(): Plugin {
  return {
    name: 'downtify:karaoke-entry',
    config(_config, env) {
      if (env.isSsrBuild || process.env.VITE_SSG === 'true') return
      return {
        build: {
          rollupOptions: {
            input: {
              karaoke: fileURLToPath(new URL('./karaoke.html', import.meta.url)),
            },
          },
        },
      }
    },
  }
}

// https://vite.dev/config/
export default defineConfig({
  plugins: [
    vue(),
    tailwindcss(),
    karaokeEntry(),
    // Installable PWA: a generated web manifest (from the shared config),
    // an auto-updating service worker, and a bounded runtime cache for
    // cover art / icons only.
    VitePWA({
      registerType: 'autoUpdate',
      // The service worker is registered explicitly from src/pwa (the
      // client entry), so the plugin must not inject its own registration.
      injectRegister: false,
      manifestFilename: 'manifest.webmanifest',
      includeAssets: [
        'favicon.ico',
        'favicon-16x16.png',
        'favicon-32x32.png',
        'apple-touch-icon.png',
      ],
      manifest: {
        name: app.name,
        short_name: pwa.shortName,
        description: app.description,
        lang: 'en',
        theme_color: pwa.themeColor,
        background_color: pwa.backgroundColor,
        display: pwa.display,
        orientation: pwa.orientation,
        scope: pwa.scope,
        start_url: pwa.startUrl,
        // Exactly the icon sizes that ship in frontend/public.
        icons: [
          { src: '16.png', sizes: '16x16', type: 'image/png' },
          { src: '32.png', sizes: '32x32', type: 'image/png' },
          { src: '180.png', sizes: '180x180', type: 'image/png' },
          {
            src: '192.png',
            sizes: '192x192',
            type: 'image/png',
            purpose: 'any maskable',
          },
          {
            src: '512.png',
            sizes: '512x512',
            type: 'image/png',
            purpose: 'any maskable',
          },
        ],
      },
      workbox: {
        // The app shell, the prerendered HTML and the built assets.
        globPatterns: ['**/*.{js,css,html,ico,png,svg,woff2}'],
        // Non-prerendered routes fall back to the shell.
        navigateFallback: 'index.html',
        // `autoUpdate` (injectRegister is off, so set these explicitly):
        // a new build takes over without a prompt.
        skipWaiting: true,
        clientsClaim: true,
        cleanupOutdatedCaches: true,
        // Deliberately NO catch-all rule. Audio is served with HTTP Range
        // requests (see the backend's /media and /api/stream routes) and
        // must never be cached, or seeking/streaming breaks. Only cover art
        // and icons (image requests) are cached, with a bounded size/age.
        runtimeCaching: [
          {
            urlPattern: ({ request }) => request.destination === 'image',
            handler: 'CacheFirst',
            options: {
              cacheName: 'downtify-images',
              expiration: {
                maxEntries: 500,
                maxAgeSeconds: 60 * 60 * 24 * 30,
              },
              cacheableResponse: { statuses: [0, 200] },
            },
          },
        ],
      },
    }),
  ],
  define: {
    // src/config.ts reads the build-time location overrides from
    // `process.env.*`. In the browser `process` doesn't exist, so it is
    // replaced with an object holding the values that were actually set
    // (empty strings fall back to `window.location` at runtime). An empty
    // object here would blank every override and make them dead config.
    'process.env': JSON.stringify({
      PROTOCOL: process.env.PROTOCOL ?? '',
      WS_PROTOCOL: process.env.WS_PROTOCOL ?? '',
      BACKEND: process.env.BACKEND ?? '',
      PORT: process.env.PORT ?? '',
      WS_PORT: process.env.WS_PORT ?? '',
      BASEURL: process.env.BASEURL ?? '',
    }),
  },
  build: {
    rollupOptions: {
      output: {
        // Framework code and translations change rarely — keep them in
        // their own long-cached chunks. Only English (the fallback) goes
        // in `i18n`: every other language is a chunk of its own, fetched
        // when it is picked (src/i18n/index.js).
        manualChunks(id) {
          if (id.includes('node_modules')) return 'vendor'
          if (id.includes('/src/i18n/locales/') && !id.endsWith('/en.js'))
            return undefined
          if (id.includes('/src/i18n/')) return 'i18n'
        },
      },
    },
  },
  server: {
    proxy: Object.fromEntries(
      backendRoutes.map((route) => [
        route,
        { target: BACKEND, changeOrigin: true, ws: route === '/api' },
      ])
    ),
  },
  test: {
    // One pre-existing test imports a module that lives outside this
    // frontend copy (../../../downtify/integrations/companion_extension/
    // lib.js), so it can never resolve here: skip it rather than fail the
    // whole suite. Everything else runs normally.
    exclude: [
      ...configDefaults.exclude,
      'src/__tests__/companionExtension.test.js',
    ],
  },
})
