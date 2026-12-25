// Turns the answer of POST /api/{slskd,navidrome,deemix}/test into the lines
// the Settings page shows. Pure, so the mapping is unit-testable and the
// component only has to translate and draw what this returns.

/**
 * Every `<check id>_<code>` the backend can report. A code the UI doesn't
 * know (a newer backend) is shown generically rather than as a raw key.
 */
export const KNOWN_CODES = new Set([
  'config_missing',
  'connection_unreachable',
  'connection_timeout',
  'connection_bad_url',
  'connection_tls',
  'connection_not_slskd',
  'connection_not_deemix',
  'quality_unavailable',
  'connection_not_navidrome',
  'connection_http_error',
  'auth_bad_key',
  'auth_bad_credentials',
  'deemix_bad_credentials',
  'auth_api_error',
  'soulseek_ok',
  'soulseek_offline',
  'folder_ok',
  'folder_missing',
  'scan_ok',
  'scan_not_admin',
  'scan_not_admin_separate',
  'scan_bad_admin',
  'paths_real',
  'paths_generated',
])

/**
 * A `<check id>_<code>` that more than one source can report under the same
 * name but needs different wording, keyed by the source being tested.
 * Deemix's login failure arrives as `auth` + `bad_credentials`, the same
 * pair Navidrome uses, so without this it would be shown as Navidrome's
 * "rejected the username or password" — which Deemix has none of (it reads
 * an out-of-band ARL file). Scoping the key to the source keeps each source
 * saying what its own rejection means (#829).
 */
const SOURCE_KEYS = {
  deemix: { auth_bad_credentials: 'deemix_bad_credentials' },
}

/** The locale key for one check, scoped to its source. */
function checkKey(source, id, code) {
  const raw = `${id}_${code}`
  return SOURCE_KEYS[source]?.[raw] || raw
}

/** Checks that only say "fine" and are folded into "Connected to …". */
const FOLDED = new Set(['connection', 'auth'])

/**
 * `[{ status: 'ok'|'warn'|'fail', key, params }]` for a test answer, in
 * the order to show them. `key` is under `settings.test.` in the locale
 * files. `url` is what was tested, for the messages that name it, and
 * `source` (`slskd`/`navidrome`/`deemix`) which integration it was, so a
 * code two sources share is worded for the right one.
 */
export function describeTest(result, { url = '', source = '' } = {}) {
  if (!result) return []
  const lines = []
  if (result.server) {
    lines.push({
      status: 'ok',
      key: 'connected',
      params: { server: result.server },
    })
  }
  for (const check of result.checks || []) {
    if (check.status === 'ok' && FOLDED.has(check.id)) continue
    const key = checkKey(source, check.id, check.code)
    const known = KNOWN_CODES.has(key)
    lines.push({
      status: check.status,
      key: known ? key : 'unknown',
      params: {
        url,
        detail: check.detail || '',
        code: `${check.id}_${check.code}`,
      },
    })
  }
  return lines
}

/** True when a test can be started: every required field has a value. */
export function canTest(config, fields) {
  return fields.every((field) => String(config?.[field] ?? '').trim() !== '')
}

export const REQUIRED_FIELDS = {
  slskd: ['base_url', 'api_key'],
  deemix: ['base_url', 'source_dir', 'remote_dir'],
  navidrome: ['url', 'username', 'password'],
}
