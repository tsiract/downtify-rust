//! Password hashing, token hashing and random secrets.
//!
//! Everything here reproduces `downtify/auth/users.py` and `downtify/auth/core.py`
//! byte-for-byte, because stored values must keep verifying after the move to
//! Rust:
//!
//! - account passwords: `scrypt$N$r$p$<salt>$<hash>` with `N=2^15, r=8, p=1`,
//!   a fresh 16-byte salt, a 64-byte digest, and URL-safe base64 **without**
//!   padding (SEC-01a, DATA-03-1);
//! - session/device/ticket ids: the **hex SHA-256** of the secret, never the
//!   secret itself (SEC-02a, DATA-03-2/3).

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// `N = 2^15` — the scrypt cost parameter (OWASP minimum).
pub const SCRYPT_LOG_N: u8 = 15;
/// `r = 8`.
pub const SCRYPT_R: u32 = 8;
/// `p = 1`.
pub const SCRYPT_P: u32 = 1;
/// Digest length in bytes (Python's `hashlib.scrypt` default `dklen`).
pub const SCRYPT_DKLEN: usize = 64;
/// Salt length in bytes.
pub const SALT_LEN: usize = 16;

/// URL-safe base64 without padding (Python's `_b64`).
pub fn b64(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

/// Decode URL-safe base64 that may omit padding (Python's `urlsafe_b64decode`
/// with the `'=' * (-len % 4)` fix-up).
pub fn unb64(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

/// `scrypt$N$r$p$<salt>$<hash>` for `password`, with a fresh random salt.
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; SALT_LEN];
    rand::thread_rng().fill_bytes(&mut salt);
    let digest = scrypt_digest(password.as_bytes(), &salt, SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P);
    format!(
        "scrypt${}${}${}${}${}",
        (1u32 << SCRYPT_LOG_N),
        SCRYPT_R,
        SCRYPT_P,
        b64(&salt),
        b64(&digest)
    )
}

/// Whether `password` matches a [`hash_password`] value.
///
/// The stored parameters are honoured (an old hash with different `N`/`r`/`p`
/// still verifies), a malformed value returns `false`, and the comparison is
/// constant-time.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    let [scheme, n, r, p, salt_b64, hash_b64] = match parts.as_slice() {
        [scheme, n, r, p, salt, hash] => [*scheme, *n, *r, *p, *salt, *hash],
        _ => return false,
    };
    if scheme != "scrypt" {
        return false;
    }
    let (Ok(n), Ok(r), Ok(p)) = (n.parse::<u32>(), r.parse::<u32>(), p.parse::<u32>()) else {
        return false;
    };
    let (Some(salt), Some(expected)) = (unb64(salt_b64), unb64(hash_b64)) else {
        return false;
    };
    if n == 0 || (n & (n - 1)) != 0 {
        // scrypt requires N to be a power of two >= 2.
        return false;
    }
    let log_n = n.trailing_zeros() as u8;
    let digest = scrypt_digest(password.as_bytes(), &salt, log_n, r, p);
    digest.ct_eq(&expected).into()
}

/// Verify `password` against a throwaway hash so an unknown username takes as
/// long as a wrong password (DATA-03-1).
pub fn verify_against_dummy(password: &str) -> bool {
    // A fixed, valid salt keeps the KDF cost identical on every call.
    let salt = [0u8; SALT_LEN];
    let digest = scrypt_digest(password.as_bytes(), &salt, SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P);
    // The result is discarded; the point is the work, not the answer.
    digest.len() == SCRYPT_DKLEN
}

fn scrypt_digest(password: &[u8], salt: &[u8], log_n: u8, r: u32, p: u32) -> Vec<u8> {
    let params = match scrypt::Params::new(log_n, r, p, SCRYPT_DKLEN) {
        Ok(params) => params,
        Err(_) => return vec![0u8; SCRYPT_DKLEN],
    };
    let mut out = vec![0u8; SCRYPT_DKLEN];
    if scrypt::scrypt(password, salt, &params, &mut out).is_err() {
        return vec![0u8; SCRYPT_DKLEN];
    }
    out
}

/// The hex SHA-256 of `text` (Python's `_sha256`).
pub fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex(&digest)
}

/// Lowercase hex encoding.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A URL-safe random token (Python's `secrets.token_urlsafe(n)`), from the OS
/// entropy source.
pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    b64(&buf)
}

/// `bytes` random bytes from the OS entropy source.
pub fn random_bytes(bytes: usize) -> Vec<u8> {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

/// A string of `length` characters drawn uniformly from `alphabet` (Python's
/// `''.join(secrets.choice(alphabet) for _ in range(length))`).
pub fn random_alphabet(alphabet: &[u8], length: usize) -> String {
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(length);
    for _ in 0..length {
        let index = rng.next_u32() as usize % alphabet.len();
        out.push(alphabet[index] as char);
    }
    out
}

/// Padded, URL-safe base64 (Python's `urlsafe_b64encode`, used by the Subsonic
/// sealer).
pub fn b64_padded(data: &[u8]) -> String {
    URL_SAFE.encode(data)
}

/// Decode padded or unpadded URL-safe base64.
pub fn unb64_padded(text: &str) -> Option<Vec<u8>> {
    URL_SAFE
        .decode(text)
        .or_else(|_| URL_SAFE_NO_PAD.decode(text))
        .ok()
}

/// Constant-time equality over two byte slices.
pub fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// Constant-time equality over two strings (used for secret comparison).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trips_and_is_salted() {
        let first = hash_password("correct horse");
        let second = hash_password("correct horse");
        assert_ne!(first, second, "a fresh salt makes each hash unique");
        assert!(first.starts_with("scrypt$32768$8$1$"));
        assert!(verify_password("correct horse", &first));
        assert!(!verify_password("wrong", &first));
        assert!(!verify_password("correct horse", "garbage"));
    }

    #[test]
    fn honours_stored_parameters() {
        // A hash made with a cheaper N must still verify.
        let salt = [7u8; SALT_LEN];
        let digest = scrypt_digest(b"pw", &salt, 10, 8, 1);
        let stored = format!("scrypt$1024$8$1${}${}", b64(&salt), b64(&digest));
        assert!(verify_password("pw", &stored));
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn dummy_verification_always_runs() {
        assert!(verify_against_dummy("anything"));
    }

    #[test]
    fn tokens_are_url_safe_and_unique() {
        let a = random_token(32);
        let b = random_token(32);
        assert_ne!(a, b);
        assert!(!a.contains(['+', '/', '=']));
    }
}
