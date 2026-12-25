//! Mirrors `tests/test_trash_worker_unittest.py`: the separate-process bounded
//! worker moves and restores a confirmed song (with its lyrics sidecar), and
//! refuses when the requesting account is no longer an admin.
//!
//! The Python test points the worker at explicit library/auth files
//! (`--database` / `--auth-database`). This workspace keeps one file per store
//! group under `DATABASE_DIR` (DATA-00), so the worker takes `--data-dir` and
//! both stores live there — see `known-deviations.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use downtify_db::{AuthStore, DatabaseSettings, Db, StoreGroup, Value};
use downtify_library::trash::{LibraryTrash, TrashRoot, TrashSelection, WorkerMode};
use serde_json::{Value as Json, json};

/// A fresh, canonicalized scratch directory (so no-follow opens never trip over
/// `/var` -> `/private/var` on macOS).
fn base(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "downtify-worker-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(&dir).unwrap()
}

/// A store over `base` covering `base/music` (with its NAS marker), plus the
/// `music` folder beside it.
fn open(base: &Path) -> (Db, LibraryTrash, PathBuf) {
    let db = Db::new(DatabaseSettings::resolve(base.to_path_buf(), |_| None).unwrap());
    let music = base.join("music");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::write(music.join(".marker"), b"expected").unwrap();
    let roots = {
        let mut map = HashMap::new();
        map.insert(
            "music".to_string(),
            TrashRoot {
                path: music.clone(),
                marker: ".marker".to_string(),
                marker_value: "expected".to_string(),
            },
        );
        map
    };
    let store = LibraryTrash::new(db.clone(), roots, WorkerMode::External);
    (db, store, music)
}

/// Write the roots config the worker reads, naming `music`.
fn config(base: &Path, music: &Path) -> PathBuf {
    let path = base.join("roots.json");
    let body = json!({
        "version": 1,
        "roots": {
            "music": {
                "path": music.to_string_lossy(),
                "marker": ".marker",
                "marker_value": "expected",
            }
        }
    });
    std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    path
}

/// One confirmed song, as the route would hand it to the store.
fn selection(file: &str) -> TrashSelection {
    TrashSelection {
        stored: file.to_string(),
        root_key: "music".to_string(),
        relative: file.to_string(),
        track_id: "id".to_string(),
        metadata: json!({ "title": "Test", "artist": "Artist", "album": "Album" }),
        extra_sidecars: Vec::new(),
    }
}

/// Create an admin and return its id (the first account is id `1`).
async fn admin(db: &Db) -> i64 {
    let auth = AuthStore::new(db.clone());
    auth.ensure_schema().await.unwrap();
    auth.create("admin", "sup3r-secret", "admin")
        .await
        .unwrap()
        .id
}

/// Run the worker for one pass.
fn run_worker(config: &Path, data_dir: &Path, limit: usize) -> Output {
    let limit = limit.to_string();
    Command::new(env!("CARGO_BIN_EXE_downtify-cli"))
        .args([
            "trash-worker",
            "--config",
            config.to_str().unwrap(),
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--limit",
            &limit,
        ])
        .output()
        .unwrap()
}

fn summary(out: &Output) -> Json {
    assert!(
        out.status.success(),
        "worker failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[tokio::test]
async fn separate_process_moves_and_restores_selected_file_and_lyrics() {
    let base = base("move");
    let (db, store, music) = open(&base);
    store.ensure_schema().await.unwrap();
    let user_id = admin(&db).await;
    let config = config(&base, &music);

    let audio = music.join("test.flac");
    std::fs::write(&audio, b"synthetic audio").unwrap();
    let lyrics = music.join("test.lrc");
    std::fs::write(&lyrics, b"[00:01.00] synthetic").unwrap();

    let preview = store
        .preview(user_id, &[selection("test.flac")])
        .await
        .unwrap();
    let ids = store.confirm(user_id, &preview.confirmation).await.unwrap();

    assert_eq!(summary(&run_worker(&config, &base, 1))["succeeded"], 1);
    assert!(!audio.exists());
    assert!(!lyrics.exists());

    store.request_restore(&ids, user_id).await.unwrap();
    assert_eq!(summary(&run_worker(&config, &base, 1))["succeeded"], 1);
    assert_eq!(std::fs::read(&audio).unwrap(), b"synthetic audio");
    assert_eq!(std::fs::read(&lyrics).unwrap(), b"[00:01.00] synthetic");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn revoked_admin_does_not_move_file() {
    let base = base("revoked");
    let (db, store, music) = open(&base);
    store.ensure_schema().await.unwrap();
    let user_id = admin(&db).await;
    let config = config(&base, &music);

    let audio = music.join("test.flac");
    std::fs::write(&audio, b"synthetic audio").unwrap();
    let preview = store
        .preview(user_id, &[selection("test.flac")])
        .await
        .unwrap();
    store.confirm(user_id, &preview.confirmation).await.unwrap();

    // Revoke the admin directly: the account store refuses to demote the last
    // admin (`UPDATE users SET role='user' WHERE id=…`).
    let conn = db.conn(StoreGroup::Auth).await.unwrap();
    conn.execute(
        "UPDATE users SET role = ? WHERE id = ?",
        &[Value::text("user"), Value::int(user_id)],
    )
    .await
    .unwrap();

    assert_eq!(summary(&run_worker(&config, &base, 1))["failed"], 1);
    assert!(audio.exists());

    let _ = std::fs::remove_dir_all(&base);
}
