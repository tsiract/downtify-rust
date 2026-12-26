//! Structured debug/info logging helpers (secret redaction in log lines).
//!
//! Ports `downtify/core/telemetry.py`: the log-line half only
//! (`redact_url_secrets`). Two kinds of credential query value are masked
//! before a line reaches the terminal, the log file or a bug report:
//!
//! * a signed URL's signature, a WebSocket ticket, a pairing code, a token or
//!   a password (`_URL_SECRET`), where the whole value becomes `<redacted>`;
//! * a Subsonic request's `t`/`s`/`p` (an md5 token, a salt or a password),
//!   which are a reusable login: masked only when the same link also carries
//!   `u=` (the user), so a Subsonic URL is scrubbed while an unrelated `?s=`
//!   query is left alone.
//!
//! The value placeholder is the literal `<redacted>`, matching the Python
//! original, because Export diagnostics replaces that literal with its own
//! `REMOVED` marker after calling this function.

use std::sync::LazyLock;

use regex::Regex;

/// Query parameters that carry a credential (`_URL_SECRET`).
static URL_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([?&](?:sig|ticket|code|token|password)=)[^&\s"']+"#).expect("valid regex")
});

/// A Subsonic request: the whole link is scanned for the login parameters
/// (`_SUBSONIC_LINK`).
static SUBSONIC_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\S*[?&]u=\S*").expect("valid regex"));

/// Within a Subsonic link: the `t`, `s`, `p` or `apiKey` credential value
/// (`_SUBSONIC_SECRET`).
static SUBSONIC_SECRET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)([?&](?:t|s|p|apiKey)=)[^&\s"']+"#).expect("valid regex"));

/// `text` (a log line) with credential query values masked (`redact_url_secrets`).
pub fn redact_url_secrets(text: &str) -> String {
    let masked = SUBSONIC_LINK.replace_all(text, |caps: &regex::Captures| {
        SUBSONIC_SECRET
            .replace_all(&caps[0], "${1}<redacted>")
            .into_owned()
    });
    URL_SECRET
        .replace_all(&masked, "${1}<redacted>")
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_query_values_are_masked() {
        assert_eq!(
            redact_url_secrets("GET /stream?token=abc123"),
            "GET /stream?token=<redacted>"
        );
        assert_eq!(
            redact_url_secrets("/edit?ticket=TICKET99&x=1"),
            "/edit?ticket=<redacted>&x=1"
        );
    }

    #[test]
    fn a_subsonic_link_is_masked_but_a_plain_s_query_is_not() {
        // A `u=` marks the link as Subsonic, so `t`, `s` and `p` go.
        assert_eq!(
            redact_url_secrets("GET /rest/ping?u=bob&t=deadbeef42&s=salt99"),
            "GET /rest/ping?u=bob&t=<redacted>&s=<redacted>"
        );
        // Without a `u=`, an unrelated `s=` stays readable.
        assert_eq!(
            redact_url_secrets("search ?s=queen&q=x"),
            "search ?s=queen&q=x"
        );
    }
}
