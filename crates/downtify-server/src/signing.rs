//! Signed URLs: a short-lived link a paired app can fetch without a header.
//!
//! Reproduces `UrlSigner` in `downtify/auth/core.py`. A URL is signed with the
//! key kept in `<data>/.auth_secret` (32 bytes, mode `0600`, made on first use):
//! the canonical string is `method\npath\nurlencode(sorted(params))`, hashed
//! with HMAC-SHA256 and written URL-safe base64 without padding. Verification
//! checks the signature, the expiry and - by the caller - that the device it was
//! issued to is still paired, so revoking a device voids its URLs at once.
//! Only `GET`/`HEAD` are ever accepted (a `HEAD` is checked as the `GET` it
//! stands for).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use downtify_db::crypto::{b64, constant_time_eq};
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Default signed-URL lifetime, in seconds.
pub const SIGNED_URL_DEFAULT_TTL: i64 = 3600;
/// Longest signed-URL lifetime, in seconds.
pub const SIGNED_URL_MAX_TTL: i64 = 24 * 3600;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Percent-encode one component the way Python's `quote_plus` does (space as
/// `+`, the unreserved set left alone).
fn quote_plus(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `key=value&…` with each component percent-encoded.
fn urlencode(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-decode one component, turning `+` back into a space.
fn decode_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The pairs of a query string, blank values kept (Python's `parse_qsl` with
/// `keep_blank_values=True`).
fn parse_qsl(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((key, value)) => (decode_component(key), decode_component(value)),
            None => (decode_component(part), String::new()),
        })
        .collect()
}

/// Signs and checks URLs with the key in `<data>/.auth_secret`.
pub struct UrlSigner {
    path: PathBuf,
    secret: Vec<u8>,
}

impl UrlSigner {
    /// Load the key, or make a fresh one when the file is missing or too short.
    pub fn new(secret_path: &Path) -> Self {
        let path = secret_path.to_path_buf();
        if let Ok(data) = std::fs::read(&path)
            && data.len() >= 32
        {
            return UrlSigner { path, secret: data };
        }
        let signer = UrlSigner {
            path,
            secret: Vec::new(),
        };
        let secret = signer.rotate();
        UrlSigner {
            path: signer.path,
            secret,
        }
    }

    /// A new key: every URL signed so far stops working.
    pub fn rotate(&self) -> Vec<u8> {
        let secret = downtify_db::crypto::random_bytes(32);
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&self.path)
            {
                let _ = file.write_all(&secret);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::write(&self.path, &secret);
        }
        secret
    }

    fn signature(&self, method: &str, path: &str, params: &[(String, String)]) -> String {
        let mut sorted = params.to_vec();
        sorted.sort();
        let canonical = format!(
            "{}\n{}\n{}",
            method.to_ascii_uppercase(),
            path,
            urlencode(&sorted)
        );
        let mut mac =
            HmacSha256::new_from_slice(&self.secret).expect("hmac accepts any key length");
        mac.update(canonical.as_bytes());
        b64(&mac.finalize().into_bytes())
    }

    /// `path` with its query and `exp`/`kid`/`sig` added.
    pub fn sign_url(
        &self,
        path: &str,
        params: &[(String, String)],
        device_id: &str,
        ttl: i64,
        method: &str,
    ) -> String {
        let ttl = ttl.clamp(1, SIGNED_URL_MAX_TTL);
        let mut items: Vec<(String, String)> = params
            .iter()
            .filter(|(key, _)| key != "exp" && key != "kid" && key != "sig")
            .cloned()
            .collect();
        items.push(("exp".into(), (now_unix() + ttl).to_string()));
        items.push(("kid".into(), device_id.to_string()));
        let sig = self.signature(method, path, &items);
        let mut pairs = items;
        pairs.push(("sig".into(), sig));
        format!("{path}?{}", urlencode(&pairs))
    }

    /// The device id a signed URL was issued to, when its signature and expiry
    /// are both good; `None` otherwise. The caller still checks the device is
    /// paired.
    pub fn verify_signed(&self, method: &str, path: &str, query: &str) -> Option<String> {
        let method = method.to_ascii_uppercase();
        if method != "GET" && method != "HEAD" {
            return None;
        }
        let params = parse_qsl(query);
        let get = |key: &str| {
            params
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, value)| value.clone())
        };
        let sig = get("sig").unwrap_or_default();
        let device_id = get("kid").unwrap_or_default();
        let expires: i64 = get("exp")?.parse().ok()?;
        if sig.is_empty() || device_id.is_empty() || expires < now_unix() {
            return None;
        }
        let items: Vec<(String, String)> = params
            .iter()
            .filter(|(key, _)| key != "sig")
            .cloned()
            .collect();
        // A HEAD is checked like the GET it stands for.
        let expected = self.signature("GET", path, &items);
        if !constant_time_eq(&sig, &expected) {
            return None;
        }
        Some(device_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> (UrlSigner, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-signer-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let signer = UrlSigner::new(&dir.join(".auth_secret"));
        (signer, dir)
    }

    #[test]
    fn signed_url_round_trips() {
        let (signer, dir) = signer();
        let url = signer.sign_url(
            "/media/song.mp3",
            &[("foo".into(), "bar baz".into())],
            "abc234defgh2",
            SIGNED_URL_DEFAULT_TTL,
            "GET",
        );
        assert!(url.starts_with("/media/song.mp3?"));
        let query = url.split_once('?').unwrap().1;
        assert_eq!(
            signer
                .verify_signed("GET", "/media/song.mp3", query)
                .as_deref(),
            Some("abc234defgh2")
        );
        // A HEAD is verified as the GET it stands for.
        assert_eq!(
            signer
                .verify_signed("HEAD", "/media/song.mp3", query)
                .as_deref(),
            Some("abc234defgh2")
        );
        // A different path does not verify.
        assert!(
            signer
                .verify_signed("GET", "/media/other.mp3", query)
                .is_none()
        );
        // Only reads are accepted.
        assert!(
            signer
                .verify_signed("POST", "/media/song.mp3", query)
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_and_tampered_urls_are_refused() {
        let (signer, dir) = signer();
        let url = signer.sign_url("/list", &[], "abc234defgh2", 1, "GET");
        let query = url.split_once('?').unwrap().1;
        // A tampered signature fails.
        let tampered = query.replace("sig=", "sig=x");
        assert!(signer.verify_signed("GET", "/list", &tampered).is_none());
        // An expiry in the past fails.
        let past = format!("exp=1&kid=abc234defgh2&sig={}", "x".repeat(10));
        assert!(signer.verify_signed("GET", "/list", &past).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secret_is_reused_across_loads() {
        let (signer, dir) = signer();
        let path = dir.join(".auth_secret");
        let again = UrlSigner::new(&path);
        let url = signer.sign_url("/list", &[], "abc234defgh2", 60, "GET");
        let query = url.split_once('?').unwrap().1;
        assert!(again.verify_signed("GET", "/list", query).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
