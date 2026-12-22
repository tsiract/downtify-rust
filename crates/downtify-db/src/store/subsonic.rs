//! The Subsonic app-password store (DATA-03-5).
//!
//! Subsonic apps sign in with a password of their own, not the account's: the
//! protocol sends the password itself (`p`, plain or `enc:` hex), or
//! `t = md5(password + s)` with a random salt `s`, or an OpenSubsonic `apiKey`.
//! Each app password is a **paired device** of its account (platform
//! `Subsonic`), so it is listed and revoked with the other apps, and its last
//! use shows there.
//!
//! Two copies are kept in `subsonic_passwords` (in the auth group): the **hex
//! SHA-256** of the password (for `p` and `apiKey`) and the password **sealed**
//! with a key in `<data>/.subsonic_secret` (for the md5 challenge, which needs
//! the password back). The sealer is an HMAC-SHA256 keystream plus an HMAC tag,
//! so the database alone does not give the passwords away.
//!
//! This reproduces `downtify/subsonic/credentials.py`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac::{Hmac, Mac};
use md5::Md5;
use sha2::{Digest as _, Sha256};

use crate::conn::Value;
use crate::crypto;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::store::auth::{AuthResult, AuthStore, Device};
use crate::time;

/// The platform of a Subsonic app's device row.
pub const PLATFORM: &str = "Subsonic";
/// App-password length and alphabet (no look-alike letters): ~143 bits.
pub const PASSWORD_LENGTH: usize = 24;
const ALPHABET: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Nonce length in bytes.
const NONCE_BYTES: usize = 16;
/// Tag length in bytes.
const TAG_BYTES: usize = 16;
/// Longest password, salt, token or key looked at.
const MAX_INPUT: usize = 256;

type HmacSha256 = Hmac<Sha256>;

/// A fresh app password.
pub fn new_password() -> String {
    crypto::random_alphabet(ALPHABET, PASSWORD_LENGTH)
}

/// A `p` parameter as sent: plain, or `enc:` and its hex.
pub fn decode_password(value: &str) -> String {
    match value.strip_prefix("enc:") {
        Some(hex) => match hex_decode(hex) {
            Some(bytes) => String::from_utf8(bytes).unwrap_or_default(),
            None => String::new(),
        },
        None => value.to_string(),
    }
}

/// The hex SHA-256 of `text`.
fn sha256(text: &str) -> String {
    crypto::sha256_hex(text)
}

/// `md5(text)` as lowercase hex.
fn md5_hex(text: &str) -> String {
    let digest = Md5::digest(text.as_bytes());
    crypto::hex(&digest)
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let high = (bytes[i] as char).to_digit(16)?;
        let low = (bytes[i + 1] as char).to_digit(16)?;
        out.push((high * 16 + low) as u8);
        i += 2;
    }
    Some(out)
}

/// Seals short secrets with a key kept in its own file (mode 0600).
struct Sealer {
    key: Vec<u8>,
}

impl Sealer {
    /// Load the key at `path`, creating a fresh 32-byte key when missing or
    /// short.
    fn load(path: &Path) -> Sealer {
        if let Ok(data) = std::fs::read(path)
            && data.len() >= 32
        {
            return Sealer { key: data };
        }
        let key = crypto::random_bytes(32);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        write_private(path, &key);
        Sealer { key }
    }

    fn part(&self, label: &[u8], data: &[u8]) -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("hmac accepts any key length");
        mac.update(label);
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    }

    fn stream(&self, nonce: &[u8], length: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(length + 32);
        let mut counter: u32 = 0;
        while out.len() < length {
            let mut input = nonce.to_vec();
            input.extend_from_slice(&counter.to_be_bytes());
            out.extend_from_slice(&self.part(b"enc", &input));
            counter += 1;
        }
        out.truncate(length);
        out
    }

    fn seal(&self, secret: &str) -> String {
        let data = secret.as_bytes();
        let nonce = crypto::random_bytes(NONCE_BYTES);
        let stream = self.stream(&nonce, data.len());
        let body: Vec<u8> = data.iter().zip(stream.iter()).map(|(a, b)| a ^ b).collect();
        let mut tag_input = nonce.clone();
        tag_input.extend_from_slice(&body);
        let mut raw = nonce.clone();
        raw.extend_from_slice(&self.part(b"tag", &tag_input)[..TAG_BYTES]);
        raw.extend_from_slice(&body);
        crypto::b64_padded(&raw)
    }

    fn open(&self, boxed: &str) -> Option<String> {
        let raw = crypto::unb64_padded(boxed)?;
        if raw.len() < NONCE_BYTES + TAG_BYTES {
            return None;
        }
        let nonce = &raw[..NONCE_BYTES];
        let tag = &raw[NONCE_BYTES..NONCE_BYTES + TAG_BYTES];
        let body = &raw[NONCE_BYTES + TAG_BYTES..];
        let mut tag_input = nonce.to_vec();
        tag_input.extend_from_slice(body);
        let expected = &self.part(b"tag", &tag_input)[..TAG_BYTES];
        if !crypto::constant_time_eq_bytes(tag, expected) {
            return None;
        }
        let stream = self.stream(nonce, body.len());
        let data: Vec<u8> = body.iter().zip(stream.iter()).map(|(a, b)| a ^ b).collect();
        String::from_utf8(data).ok()
    }
}

/// Write `data` to `path`, restricting it to the owner where the platform
/// allows.
fn write_private(path: &Path, data: &[u8]) {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = file.write_all(data);
            return;
        }
    }
    let _ = std::fs::write(path, data);
}

/// An app that signed in, and its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsonicPrincipal {
    /// The device id (the app password's `auth_devices` row).
    pub device_id: String,
    /// The owner's id.
    pub user_id: i64,
    /// The owner's username.
    pub username: String,
    /// The owner's role.
    pub role: String,
}

/// App passwords of Subsonic apps, on top of [`AuthStore`] (DATA-03-5).
#[derive(Clone)]
pub struct SubsonicStore {
    db: Db,
    auth: AuthStore,
    sealer: Arc<Sealer>,
}

const COLUMNS: &str = "p.device_id AS device_id, p.user_id AS user_id, \
     p.secret_hash AS secret_hash, p.secret_box AS secret_box, \
     d.last_seen_at AS last_seen_at, u.username AS username, u.role AS role";
const FROM: &str = "FROM subsonic_passwords p \
     JOIN auth_devices d ON d.id = p.device_id \
     JOIN users u ON u.id = p.user_id \
     WHERE d.revoked_at IS NULL";

impl SubsonicStore {
    /// Build the store over the shared persistence handle, sealing with the key
    /// at `<data>/.subsonic_secret`.
    pub fn new(db: Db) -> Self {
        let key_path: PathBuf = db.data_dir().join(".subsonic_secret");
        let sealer = Sealer::load(&key_path);
        SubsonicStore {
            auth: AuthStore::new(db.clone()),
            db,
            sealer: Arc::new(sealer),
        }
    }

    /// Create a new app password for `user_id`: `(device, password)`. The
    /// password is shown once and never handed out again.
    pub async fn create(&self, user_id: i64, name: &str, ip: &str) -> AuthResult<(Device, String)> {
        let label = if name.is_empty() {
            "Subsonic app"
        } else {
            name
        };
        let (device, _token) = self
            .auth
            .create_device(label, PLATFORM, ip, user_id)
            .await?;
        let password = new_password();
        let conn = self.db.conn(StoreGroup::Auth).await?;
        conn.execute(
            "INSERT INTO subsonic_passwords (device_id, user_id, secret_hash, secret_box, created_at) \
             VALUES (?, ?, ?, ?, ?)",
            &[
                Value::text(&device.id),
                Value::int(user_id),
                Value::text(sha256(&password)),
                Value::text(self.sealer.seal(&password)),
                Value::text(time::now_iso()),
            ],
        )
        .await?;
        Ok((device, password))
    }

    /// Who an `apiKey` belongs to, or `None`.
    pub async fn check_api_key(
        &self,
        key: &str,
        ip: &str,
    ) -> AuthResult<Option<SubsonicPrincipal>> {
        if key.is_empty() || key.len() > MAX_INPUT {
            return Ok(None);
        }
        let digest = sha256(key);
        let conn = self.db.conn(StoreGroup::Auth).await?;
        let row = conn
            .fetch_optional(
                &format!("SELECT {COLUMNS} {FROM} AND p.secret_hash = ?"),
                &[Value::text(&digest)],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(self.signed_in(&row, ip).await?)),
            None => Ok(None),
        }
    }

    /// Who signs in with `username` and an app *password*.
    pub async fn check_password(
        &self,
        username: &str,
        password: &str,
        ip: &str,
    ) -> AuthResult<Option<SubsonicPrincipal>> {
        if username.is_empty() || password.is_empty() || password.len() > MAX_INPUT {
            return Ok(None);
        }
        let digest = sha256(password);
        let mut matched = None;
        for row in self.rows_of(username).await? {
            if crypto::constant_time_eq(&row.text("secret_hash")?, &digest) {
                matched = Some(row);
            }
        }
        match matched {
            Some(row) => Ok(Some(self.signed_in(&row, ip).await?)),
            None => Ok(None),
        }
    }

    /// Who signs in with `username` and `t = md5(password + s)`.
    pub async fn check_token(
        &self,
        username: &str,
        token: &str,
        salt: &str,
        ip: &str,
    ) -> AuthResult<Option<SubsonicPrincipal>> {
        if username.is_empty()
            || token.is_empty()
            || salt.is_empty()
            || token.len() > MAX_INPUT
            || salt.len() > MAX_INPUT
        {
            return Ok(None);
        }
        let token = token.to_lowercase();
        let mut matched = None;
        for row in self.rows_of(username).await? {
            let Some(secret) = self.sealer.open(&row.text("secret_box")?) else {
                continue;
            };
            // MD5 is what the Subsonic protocol asks for.
            let expected = md5_hex(&format!("{secret}{salt}"));
            if crypto::constant_time_eq(&expected, &token) {
                matched = Some(row);
            }
        }
        match matched {
            Some(row) => Ok(Some(self.signed_in(&row, ip).await?)),
            None => Ok(None),
        }
    }

    /// Every app password row of `username` (case-insensitively), live apps
    /// only.
    async fn rows_of(&self, username: &str) -> AuthResult<Vec<crate::conn::AnyRow>> {
        let conn = self.db.conn(StoreGroup::Auth).await?;
        Ok(conn
            .fetch_all(
                &format!("SELECT {COLUMNS} {FROM} AND lower(u.username) = lower(?)"),
                &[Value::text(username)],
            )
            .await?)
    }

    /// Note the app was used (at most once a minute) and describe who it is.
    async fn signed_in(
        &self,
        row: &crate::conn::AnyRow,
        ip: &str,
    ) -> AuthResult<SubsonicPrincipal> {
        let device_id = row.text("device_id")?;
        self.touch(&device_id, row.opt_text("last_seen_at")?, ip)
            .await?;
        Ok(SubsonicPrincipal {
            device_id,
            user_id: row.i64("user_id")?,
            username: row.text("username")?,
            role: row.text("role")?,
        })
    }

    async fn touch(&self, device_id: &str, seen: Option<String>, ip: &str) -> AuthResult<()> {
        let now = chrono::Utc::now();
        let last = seen.as_deref().and_then(time::parse_iso);
        if let Some(last) = last
            && (now - last).num_seconds() < 60
        {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Auth).await?;
        conn.execute(
            "UPDATE auth_devices SET last_seen_at = ?, last_ip = ? WHERE id = ?",
            &[
                Value::text(time::format_iso(now)),
                Value::text(ip.chars().take(64).collect::<String>()),
                Value::text(device_id),
            ],
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;
    use crate::store::auth::{DEFAULT_USERNAME, PublicUser};

    async fn fixture() -> (SubsonicStore, PublicUser, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-subsonic-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let auth = AuthStore::new(db.clone());
        auth.ensure_schema().await.unwrap();
        auth.ensure_default_admin(false).await.unwrap();
        let admin = auth.by_username(DEFAULT_USERNAME).await.unwrap().unwrap();
        (SubsonicStore::new(db), admin, dir)
    }

    #[test]
    fn decodes_plain_and_encoded_passwords() {
        assert_eq!(decode_password("secret"), "secret");
        assert_eq!(decode_password("enc:736563726574"), "secret");
        assert_eq!(decode_password("enc:zz"), "");
    }

    #[tokio::test]
    async fn seal_round_trips_and_rejects_tampering() {
        let dir = std::env::temp_dir().join(format!("downtify-seal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sealer = Sealer::load(&dir.join(".subsonic_secret"));
        assert!(dir.join(".subsonic_secret").exists());

        let boxed = sealer.seal("hunter2");
        assert_eq!(sealer.open(&boxed).as_deref(), Some("hunter2"));

        // A flipped character fails the tag check.
        let mut broken = boxed.clone();
        let last = broken.pop().unwrap();
        broken.push(if last == 'A' { 'B' } else { 'A' });
        assert!(sealer.open(&broken).is_none());

        // A second load reads the same key back.
        let again = Sealer::load(&dir.join(".subsonic_secret"));
        assert_eq!(again.open(&boxed).as_deref(), Some("hunter2"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn app_passwords_check_by_all_three_ways() {
        let (store, admin, dir) = fixture().await;
        let (device, password) = store.create(admin.id, "My app", "1.2.3.4").await.unwrap();
        assert_eq!(device.platform, PLATFORM);

        // apiKey: the password itself.
        let by_key = store.check_api_key(&password, "").await.unwrap().unwrap();
        assert_eq!(by_key.user_id, admin.id);
        assert_eq!(by_key.device_id, device.id);

        // p: username + password.
        let by_password = store
            .check_password(DEFAULT_USERNAME, &password, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_password.user_id, admin.id);

        // t = md5(password + salt).
        let salt = "abcdefgh";
        let token = md5_hex(&format!("{password}{salt}"));
        let by_token = store
            .check_token(DEFAULT_USERNAME, &token, salt, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_token.user_id, admin.id);

        // Wrong password / token are refused.
        assert!(
            store
                .check_password(DEFAULT_USERNAME, "nope", "")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .check_token(DEFAULT_USERNAME, &md5_hex("wrong"), salt, "")
                .await
                .unwrap()
                .is_none()
        );

        // Revoking the app takes it out of every way.
        let auth = AuthStore::new(Db::new(
            DatabaseSettings::resolve(dir.clone(), |_| None).unwrap(),
        ));
        auth.revoke_device(&device.id).await.unwrap();
        assert!(store.check_api_key(&password, "").await.unwrap().is_none());
        assert!(
            store
                .check_password(DEFAULT_USERNAME, &password, "")
                .await
                .unwrap()
                .is_none()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
