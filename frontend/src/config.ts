// Runtime server location, overridable at build time via `process.env.*`
// (see vite.config.ts `define`). Read from `window.location` in the
// browser; guarded so the SSG prerender, which runs in Node, can import
// this module without a `window`.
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
  WS_PROTOCOL: process.env.WS_PROTOCOL || locationIsHttps() ? 'wss:' : 'ws:',
  BACKEND: process.env.BACKEND || locationHostname(),
  PORT: process.env.PORT || locationPort(),
  WS_PORT: process.env.WS_PORT || locationPort(),
  BASEURL: process.env.BASEURL || '',
}

export default config
