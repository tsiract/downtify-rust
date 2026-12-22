//! The six store groups.
//!
//! The abstraction knows exactly six groups by name; on the file backend each
//! maps to one SQLite file under `DATABASE_DIR`, and on the server backend all
//! six collapse into one database/schema (DATA-00). Store code always asks the
//! runtime for its target *by group*, never by file or table.

use std::path::{Path, PathBuf};

/// One of the six persistence groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StoreGroup {
    /// Catalogue, playlists, queue, ownership, upgrades, likes, podcasts, cache.
    Library,
    /// Monitor watches, processed state, download policy and history.
    Monitor,
    /// Accounts, sessions, devices, OIDC identities, Subsonic passwords.
    Auth,
    /// The audit log and traffic counters.
    Activity,
    /// The Doctor's audio-hash idempotency cache.
    DoctorHashes,
    /// The Doctor's "kept apart" idempotency cache.
    DoctorDupes,
}

/// Every group, in the order they are created and migrated.
pub const GROUPS: [StoreGroup; 6] = [
    StoreGroup::Library,
    StoreGroup::Monitor,
    StoreGroup::Auth,
    StoreGroup::Activity,
    StoreGroup::DoctorHashes,
    StoreGroup::DoctorDupes,
];

impl StoreGroup {
    /// Every group, in creation order.
    pub const ALL: [StoreGroup; 6] = GROUPS;

    /// The wire/registry name (`library`, `monitor`, `auth`, `activity`,
    /// `doctor_hashes`, `doctor_dupes`).
    pub fn as_str(self) -> &'static str {
        match self {
            StoreGroup::Library => "library",
            StoreGroup::Monitor => "monitor",
            StoreGroup::Auth => "auth",
            StoreGroup::Activity => "activity",
            StoreGroup::DoctorHashes => "doctor_hashes",
            StoreGroup::DoctorDupes => "doctor_dupes",
        }
    }

    /// Parse a registry name back into a group.
    pub fn parse(value: &str) -> Option<StoreGroup> {
        match value {
            "library" => Some(StoreGroup::Library),
            "monitor" => Some(StoreGroup::Monitor),
            "auth" => Some(StoreGroup::Auth),
            "activity" => Some(StoreGroup::Activity),
            "doctor_hashes" => Some(StoreGroup::DoctorHashes),
            "doctor_dupes" => Some(StoreGroup::DoctorDupes),
            _ => None,
        }
    }

    /// The SQLite file name for this group, relative to `DATABASE_DIR`
    /// (DATA-00 §Groups).
    pub fn sqlite_file(self) -> &'static str {
        match self {
            StoreGroup::Library => "downtify_library.db",
            StoreGroup::Monitor => "downtify_monitor.db",
            StoreGroup::Auth => "downtify_auth.db",
            StoreGroup::Activity => "downtify_activity.db",
            StoreGroup::DoctorHashes => "doctor/audio_hashes.db",
            StoreGroup::DoctorDupes => "doctor/duplicates.db",
        }
    }

    /// The SQLite database path for this group under `data_dir`.
    pub fn sqlite_path(self, data_dir: &Path) -> PathBuf {
        data_dir.join(self.sqlite_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_groups_with_stable_names() {
        assert_eq!(StoreGroup::ALL.len(), 6);
        for group in StoreGroup::ALL {
            assert_eq!(StoreGroup::parse(group.as_str()), Some(group));
        }
    }

    #[test]
    fn doctor_groups_live_under_a_subfolder() {
        let data = Path::new("/data");
        assert_eq!(
            StoreGroup::DoctorHashes.sqlite_path(data),
            PathBuf::from("/data/doctor/audio_hashes.db")
        );
        assert_eq!(
            StoreGroup::Library.sqlite_path(data),
            PathBuf::from("/data/downtify_library.db")
        );
    }
}
