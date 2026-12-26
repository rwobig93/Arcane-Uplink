//! Setting a damaged database aside so the store can start fresh.
//!
//! Only damage SQLite itself reports counts (see
//! [`StoreError::is_corruption`]), and only when a second attempt to open the
//! database reports it too. The files are renamed, never deleted, and at most
//! [`MAX_DAMAGED_COPIES`] are kept: past that the store refuses to start
//! rather than fill a failing disk with copies.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use time::{Date, Month, PrimitiveDateTime, Time};
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::schema::supported_schema_version;

/// Damaged databases kept beside the current one.
pub const MAX_DAMAGED_COPIES: usize = 3;

/// Files SQLite keeps beside a database, by suffix.
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// A damaged database kept next to the one that replaced it. Its write-ahead
/// log keeps the same name plus `-wal`, so SQLite tools open both together.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DamagedCopy {
    pub set_aside_at: Timestamp,
    pub path: PathBuf,
}

impl DamagedCopy {
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The damaged copies kept beside `db_path`, oldest first.
    pub fn list(db_path: &Path) -> io::Result<Vec<Self>> {
        let naming = Naming::of(db_path);
        let mut copies = Vec::new();
        for entry in std::fs::read_dir(naming.folder())? {
            let name = entry?.file_name();
            if let Some(set_aside_at) = name.to_str().and_then(|name| naming.parse(name)) {
                copies.push(Self {
                    set_aside_at,
                    path: db_path.with_file_name(name),
                });
            }
        }
        copies.sort();
        Ok(copies)
    }

    /// Renames the database at `db_path` and its sidecar files. `damage` is
    /// why it could not be opened. On an error every file is back in place.
    pub(crate) fn set_aside(
        db_path: &Path,
        damage: &StoreError,
        now: Timestamp,
    ) -> Result<Self, StoreError> {
        let not_set_aside = |source: io::Error| StoreError::NotSetAside {
            damage: damage.to_string(),
            source,
        };
        // A newer version's database can look damaged to this build, whose
        // SQLite may not know its format.
        if let Some(found) = header_schema_version(db_path).map_err(not_set_aside)? {
            let supported = supported_schema_version();
            if found > supported {
                return Err(StoreError::SchemaTooNew { found, supported });
            }
        }
        let kept = Self::list(db_path).map_err(not_set_aside)?.len();
        if kept >= MAX_DAMAGED_COPIES {
            return Err(StoreError::TooManyDamagedCopies {
                damage: damage.to_string(),
                kept,
            });
        }
        let copy = Self::free_name(db_path, now).map_err(not_set_aside)?;
        // The database goes last: SQLite deletes a write-ahead log it finds
        // without one.
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        for suffix in SIDECARS.into_iter().chain([""]) {
            let (from, to) = (suffixed(db_path, suffix), suffixed(&copy.path, suffix));
            match std::fs::rename(&from, &to) {
                Ok(()) => moved.push((from, to)),
                Err(err) if err.kind() == io::ErrorKind::NotFound && !suffix.is_empty() => {}
                Err(err) => {
                    for (from, to) in moved.into_iter().rev() {
                        if let Err(err) = std::fs::rename(&to, &from) {
                            tracing::error!(%err, file = %to.display(), "file not moved back");
                        }
                    }
                    return Err(not_set_aside(err));
                }
            }
        }
        Ok(copy)
    }

    /// A copy named after `now`, or the first later second no file uses yet:
    /// a rename replaces an existing file on some systems.
    fn free_name(db_path: &Path, now: Timestamp) -> io::Result<Self> {
        let naming = Naming::of(db_path);
        let mut at = now.replace_nanosecond(0).unwrap_or(now);
        loop {
            let path = db_path.with_file_name(naming.format(at));
            let mut taken = false;
            for suffix in SIDECARS.into_iter().chain([""]) {
                taken |= suffixed(&path, suffix).try_exists()?;
            }
            if !taken {
                return Ok(Self {
                    set_aside_at: at,
                    path,
                });
            }
            at += time::Duration::SECOND;
        }
    }
}

/// `store.db` set aside becomes `store.damaged-20261226-013005.db` (UTC).
struct Naming<'a> {
    db_path: &'a Path,
    prefix: String,
    suffix: String,
}

impl<'a> Naming<'a> {
    fn of(db_path: &'a Path) -> Self {
        let part = |part: Option<&std::ffi::OsStr>| {
            part.map(|part| part.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let extension = part(db_path.extension());
        Self {
            db_path,
            prefix: format!("{}.damaged-", part(db_path.file_stem())),
            suffix: match extension.is_empty() {
                true => String::new(),
                false => format!(".{extension}"),
            },
        }
    }

    fn folder(&self) -> &Path {
        self.db_path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    }

    fn format(&self, at: Timestamp) -> String {
        format!(
            "{}{:04}{:02}{:02}-{:02}{:02}{:02}{}",
            self.prefix,
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second(),
            self.suffix
        )
    }

    fn parse(&self, name: &str) -> Option<Timestamp> {
        let stamp = name
            .strip_prefix(&self.prefix)?
            .strip_suffix(&self.suffix)?;
        let (date, clock) = stamp.split_once('-')?;
        if date.len() != 8 || clock.len() != 6 {
            return None;
        }
        let number = |text: &str, from: usize, to: usize| text.get(from..to)?.parse::<u8>().ok();
        let date = Date::from_calendar_date(
            date.get(..4)?.parse().ok()?,
            Month::try_from(number(date, 4, 6)?).ok()?,
            number(date, 6, 8)?,
        )
        .ok()?;
        let clock = Time::from_hms(
            number(clock, 0, 2)?,
            number(clock, 2, 4)?,
            number(clock, 4, 6)?,
        )
        .ok()?;
        Some(PrimitiveDateTime::new(date, clock).assume_utc())
    }
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The `user_version` in the file's header, `None` when the file is too short
/// or does not start like a SQLite database.
fn header_schema_version(db_path: &Path) -> io::Result<Option<u32>> {
    const MAGIC: &[u8] = b"SQLite format 3\0";
    const USER_VERSION: std::ops::Range<usize> = 60..64;
    let mut header = Vec::with_capacity(USER_VERSION.end);
    std::fs::File::open(db_path)?
        .take(USER_VERSION.end as u64)
        .read_to_end(&mut header)?;
    if !header.starts_with(MAGIC) {
        return Ok(None);
    }
    Ok(header
        .get(USER_VERSION)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_be_bytes))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use rusqlite::Connection;
    use tempfile::TempDir;

    use super::*;
    use crate::compact::Compactor;
    use crate::{Store, StoreConfig};

    /// A database with a setting saved, closed again.
    struct Fixture {
        dir: TempDir,
        path: PathBuf,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("store.db");
            let fixture = Self { dir, path };
            let store = fixture.open().await.expect("create the store");
            store
                .settings()
                .set("kept", vec![1], 1)
                .await
                .expect("save a setting");
            drop(store);
            fixture.wait_until_closed().await;
            fixture
        }

        /// The store's threads close their connections after it is dropped. A
        /// connection that closes last removes the write-ahead log, unless it
        /// is a read-only one, so this opens its own until that happens.
        async fn wait_until_closed(&self) {
            for _ in 0..500 {
                if let Ok(conn) = Connection::open(&self.path) {
                    let _ = conn.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(()));
                }
                if !suffixed(&self.path, "-wal").exists() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("the store did not close");
        }

        async fn open(&self) -> Result<Store, StoreError> {
            let mut config = StoreConfig::at_path(&self.path);
            config.writer_batch.flush_interval = std::time::Duration::from_millis(10);
            Store::open_or_recover(config, &Compactor::startup(Arc::new(|_| None)))
                .await
                .map(|(store, _)| store)
        }

        fn setting(store: &Store) -> Option<Vec<u8>> {
            let row = store.settings().get("kept").expect("read a setting");
            row.map(|row| row.value)
        }

        fn overwrite(&self, at: usize, bytes: &[u8]) {
            let mut file = std::fs::read(&self.path).expect("read");
            file[at..at + bytes.len()].copy_from_slice(bytes);
            std::fs::write(&self.path, file).expect("damage the file");
        }

        fn copies(&self) -> Vec<DamagedCopy> {
            DamagedCopy::list(&self.path).expect("list")
        }

        /// The files that hold data. A failed open may leave an empty log and
        /// its index behind, which SQLite rebuilds.
        fn files(&self) -> BTreeMap<String, Vec<u8>> {
            std::fs::read_dir(self.dir.path())
                .expect("read dir")
                .map(|entry| {
                    let path = entry.expect("entry").path();
                    let name = path.file_name().expect("name").to_string_lossy().into();
                    (name, path)
                })
                .filter(|(name, _): &(String, PathBuf)| !name.ends_with("-shm"))
                .map(|(name, path)| (name, std::fs::read(path).expect("read")))
                .filter(|(_, bytes)| !bytes.is_empty())
                .collect()
        }
    }

    #[tokio::test]
    async fn a_damaged_database_is_kept_with_its_log_and_a_new_one_starts() {
        let damages: [fn(&mut Vec<u8>); 3] = [
            |bytes| bytes.fill(0),
            |bytes| bytes.truncate(bytes.len() / 2),
            |bytes| bytes[100..200].fill(0xff),
        ];
        for damage in damages {
            let fixture = Fixture::new().await;
            let mut bytes = std::fs::read(&fixture.path).expect("read");
            damage(&mut bytes);
            std::fs::write(&fixture.path, &bytes).expect("damage");
            let wal = b"left over log".to_vec();
            std::fs::write(suffixed(&fixture.path, "-wal"), &wal).expect("log");

            let store = fixture.open().await.expect("starts fresh");
            assert_eq!(Fixture::setting(&store), None);
            store
                .settings()
                .set("kept", vec![2], 1)
                .await
                .expect("the new database works");
            let copies = fixture.copies();
            assert_eq!(copies.len(), 1);
            assert_eq!(std::fs::read(&copies[0].path).expect("copy"), bytes);
            let kept_wal = std::fs::read(suffixed(&copies[0].path, "-wal")).expect("log copy");
            assert_eq!(kept_wal, wal);
            drop(store);
            fixture.wait_until_closed().await;

            let store = fixture.open().await.expect("the next start");
            assert_eq!(Fixture::setting(&store), Some(vec![2]));
            assert_eq!(fixture.copies(), copies, "nothing more is set aside");
        }
    }

    #[tokio::test]
    async fn a_database_from_a_newer_version_is_never_set_aside() {
        let newer = supported_schema_version() + 1;
        for also_unreadable in [false, true] {
            let fixture = Fixture::new().await;
            fixture.overwrite(60, &newer.to_be_bytes());
            if also_unreadable {
                // A file format version no current SQLite can read.
                fixture.overwrite(18, &[9, 9]);
            }
            let before = fixture.files();
            let err = fixture.open().await.err().expect("refused");
            assert!(err.is_schema_too_new(), "{err}");
            assert_eq!(fixture.files(), before);
        }
    }

    #[tokio::test]
    async fn a_locked_database_is_never_set_aside() {
        let fixture = Fixture::new().await;
        let other = Connection::open(&fixture.path).expect("open");
        other
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .expect("lock");
        let err = fixture.open().await.err().expect("locked");
        assert!(!err.is_corruption(), "{err}");
        assert!(fixture.copies().is_empty());
        drop(other);
        let store = fixture.open().await.expect("open once unlocked");
        assert_eq!(Fixture::setting(&store), Some(vec![1]));
    }

    #[test]
    fn only_damage_reported_by_sqlite_counts_as_corruption() {
        use rusqlite::ffi;
        let failure = |code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
        for code in [
            ffi::SQLITE_CORRUPT,
            ffi::SQLITE_CORRUPT_INDEX,
            ffi::SQLITE_NOTADB,
        ] {
            assert!(StoreError::Sqlite(failure(code)).is_corruption(), "{code}");
            let migration = rusqlite_migration::Error::RusqliteError {
                query: String::new(),
                err: failure(code),
            };
            assert!(StoreError::Migration(migration).is_corruption(), "{code}");
        }
        for code in [
            ffi::SQLITE_ERROR,
            ffi::SQLITE_PERM,
            ffi::SQLITE_BUSY,
            ffi::SQLITE_LOCKED,
            ffi::SQLITE_NOMEM,
            ffi::SQLITE_READONLY,
            ffi::SQLITE_IOERR,
            ffi::SQLITE_IOERR_CORRUPTFS,
            ffi::SQLITE_FULL,
            ffi::SQLITE_CANTOPEN,
            ffi::SQLITE_CONSTRAINT,
            ffi::SQLITE_AUTH,
        ] {
            assert!(!StoreError::Sqlite(failure(code)).is_corruption(), "{code}");
        }
        assert!(!StoreError::from(io::Error::from(io::ErrorKind::InvalidData)).is_corruption());
    }

    #[tokio::test]
    async fn repeated_damage_stops_at_the_copy_limit_and_leaves_the_files_alone() {
        let fixture = Fixture::new().await;
        for kept in 1..=MAX_DAMAGED_COPIES {
            std::fs::write(&fixture.path, vec![0; 4096]).expect("damage");
            let store = fixture.open().await.expect("starts fresh");
            assert_eq!(fixture.copies().len(), kept);
            drop(store);
            fixture.wait_until_closed().await;
        }
        std::fs::write(&fixture.path, vec![0; 4096]).expect("damage");
        let before = fixture.files();
        let err = fixture.open().await.err().expect("refused");
        assert!(matches!(err, StoreError::TooManyDamagedCopies { .. }));
        assert!(err.needs_user_action());
        assert_eq!(fixture.files(), before);
    }

    /// An open SQLite handle blocks a rename on Windows only.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_database_that_cannot_be_moved_keeps_its_log() {
        let fixture = Fixture::new().await;
        std::fs::write(&fixture.path, vec![0; 4096]).expect("damage");
        std::fs::write(suffixed(&fixture.path, "-wal"), b"log").expect("log");
        let before = fixture.files();
        let holder = Connection::open(&fixture.path).expect("hold the file open");
        let err = fixture.open().await.err().expect("not moved");
        assert!(matches!(err, StoreError::NotSetAside { .. }), "{err}");
        drop(holder);
        assert_eq!(fixture.files(), before);
    }

    #[test]
    fn copies_are_recognised_by_their_full_name_only() {
        let naming = Naming::of(Path::new("/data/store.db"));
        let at = time::OffsetDateTime::from_unix_timestamp(1_798_248_605).expect("time");
        let name = naming.format(at);
        assert_eq!(name, "store.damaged-20261226-013005.db");
        assert_eq!(naming.parse(&name), Some(at));
        for other in [
            "store.db",
            "store.damaged-20261226-013005.db-wal",
            "store.damaged-20261326-013005.db",
            "store.damaged-2026122-0130055.db",
            "other.damaged-20261226-013005.db",
        ] {
            assert_eq!(naming.parse(other), None, "{other}");
        }
    }
}
