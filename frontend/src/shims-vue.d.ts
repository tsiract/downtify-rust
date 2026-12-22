/// <reference types="vite/client" />
/// <reference types="vite-plugin-pwa/client" />

// Single-file components are typed by `vue-tsc`; this shim keeps plain
// TypeScript files (and editors using `tsc`) able to import them.
declare module '*.vue' {
  import type { DefineComponent } from 'vue'

  const component: DefineComponent<
    Record<string, unknown>,
    Record<string, unknown>,
    unknown
  >
  export default component
}
