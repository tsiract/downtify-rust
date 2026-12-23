// Runtime server location, overridable at build time via `process.env.*`
// (see vite.config.ts `define`). Read from `window.location` in the
// browser; guarded so the SSG prerender, which runs in Node, can import
// this module without a `window`.
//
// The values both sides share - the API prefix and the WebSocket path -
// are NOT hardcoded here: they are hydrated from the generated shared
// config (config/downtify.config.json → src/generated/app-config.ts), the
// same source the Rust server reads. That is what keeps the two ends from
// drifting on what the API surface is called.
import { appConfig } from './generated/app-config'

const hasWindow = typeof window !== 'undefined'

function locationProtocol(): string {
  return hasWindow ? window.location.protocol : ''
}

function locationHostname(): string {
  return hasWindow ? window.location.hostname : ''
}

function locationPort(): string {
  return hasWindow ? window.location.port : ''
}

function locationIsHttps(): boolean {
  return hasWindow ? window.location.protocol === 'https:' : false
}

const config = {
  PROTOCOL: process.env.PROTOCOL || locationProtocol(),
  // Parenthesised: `||` binds tighter than `?:`, so without them a value
  // in WS_PROTOCOL would be ignored and the https check would decide.
  WS_PROTOCOL: process.env.WS_PROTOCOL || (locationIsHttps() ? 'wss:' : 'ws:'),
  BACKEND: process.env.BACKEND || locationHostname(),
  PORT: process.env.PORT || locationPort(),
  WS_PORT: process.env.WS_PORT || locationPort(),
  BASEURL: process.env.BASEURL || '',

  // Hydrated from the shared config (see the header).
  API_PREFIX: appConfig.server.apiPrefix,
  WS_PATH: appConfig.server.wsPath,
}

export default config
