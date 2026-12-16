//! Versioned database files in a geoip directory.
//!
//! A mapped database must never be written to in place, and on Windows a
//! mapped file cannot be replaced by a rename either, so every install gets a
//! new name, `<stem>-<version>.mmdb`, with a version above any already in the
//! directory. Readers open the newest version that opens; versions older than
//! the one in use are removed once nothing maps them any more. A
//! `<stem>.mmdb` left by earlier releases counts as [`LEGACY_VERSION`], so it
//! keeps loading until the first versioned install supersedes it.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::geoip::{GeoIpDatabase, GeoIpError};

const EXTENSION: &str = "mmdb";

/// Version of the unversioned `<stem>.mmdb` file; every install is newer.
pub const LEGACY_VERSION: u64 = 0;

/// One database file found in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledVersion {
    pub version: u64,
    pub path: PathBuf,
}

/// The newest version of a database that opened.
pub struct OpenedVersion {
    pub installed: InstalledVersion,
    pub database: GeoIpDatabase,
    /// Newer versions that failed to open, newest first.
    pub skipped: Vec<GeoIpError>,
}

/// What a cleanup pass removed and what it could not.
#[derive(Debug, Default)]
pub struct Removal {
    pub removed: Vec<PathBuf>,
    /// Files that are still there, typically because they are still mapped
    /// on Windows. A later pass tries again.
    pub failed: Vec<(PathBuf, std::io::Error)>,
}

impl Removal {
    fn remove(&mut self, path: PathBuf) {
        match std::fs::remove_file(&path) {
            Ok(()) => self.removed.push(path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => self.failed.push((path, err)),
        }
    }
}

/// The versions of one database (`stem`, e.g. `dbip-city-lite`) in `dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedDatabase {
    dir: PathBuf,
    stem: String,
}

impl VersionedDatabase {
    pub fn new(dir: impl Into<PathBuf>, stem: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            stem: stem.into(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `<dir>/<stem>.mmdb`, the name used before databases were versioned.
    pub fn legacy_path(&self) -> PathBuf {
        self.dir.join(format!("{}.{EXTENSION}", self.stem))
    }

    /// `<dir>/<stem>-<version>.mmdb`.
    pub fn version_path(&self, version: u64) -> PathBuf {
        self.dir
            .join(format!("{}-{version}.{EXTENSION}", self.stem))
    }

    /// The version a file name of this database carries; `None` for any other
    /// file.
    pub fn version_of(&self, path: &Path) -> Option<u64> {
        let name = path.file_name()?.to_str()?;
        let base = name.strip_suffix(EXTENSION)?.strip_suffix('.')?;
        if base == self.stem {
            return Some(LEGACY_VERSION);
        }
        let digits = base.strip_prefix(self.stem.as_str())?.strip_prefix('-')?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    }

    /// Every version on disk, newest first. An unreadable directory has none.
    pub fn installed(&self) -> Vec<InstalledVersion> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut versions: Vec<InstalledVersion> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .filter_map(|path| {
                self.version_of(&path)
                    .map(|version| InstalledVersion { version, path })
            })
            .collect();
        versions.sort_by(|a, b| b.version.cmp(&a.version).then_with(|| a.path.cmp(&b.path)));
        versions
    }

    /// The version for the next install: the current time in milliseconds,
    /// or one above the newest version on disk when the clock is behind it.
    pub fn next_version(&self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            });
        let floor = self
            .installed()
            .first()
            .map_or(LEGACY_VERSION, |newest| newest.version)
            .saturating_add(1);
        now.max(floor)
    }

    /// Maps the newest version that opens. Newer versions that fail are
    /// reported in [`OpenedVersion::skipped`]; when every version fails, the
    /// newest one's error is returned. `Ok(None)` means none is installed.
    pub fn open_newest(&self) -> Result<Option<OpenedVersion>, GeoIpError> {
        let mut skipped = Vec::new();
        for installed in self.installed() {
            match GeoIpDatabase::open(&installed.path) {
                Ok(database) => {
                    return Ok(Some(OpenedVersion {
                        installed,
                        database,
                        skipped,
                    }))
                }
                Err(err) => skipped.push(err),
            }
        }
        if skipped.is_empty() {
            Ok(None)
        } else {
            Err(skipped.swap_remove(0))
        }
    }

    /// Removes every version older than `in_use`. Nothing is removed when
    /// `in_use` is not a file of this database.
    pub fn remove_older_than(&self, in_use: &Path) -> Removal {
        let mut removal = Removal::default();
        let Some(keep) = self.version_of(in_use) else {
            return removal;
        };
        for old in self.installed().into_iter().filter(|v| v.version < keep) {
            removal.remove(old.path);
        }
        removal
    }

    /// Removes download and staging files an interrupted install left
    /// behind. Call only while no install into the directory is running.
    pub fn remove_staged(&self) -> Removal {
        let mut removal = Removal::default();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return removal;
        };
        let prefix = self.staged_prefix();
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            let staged = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix));
            if staged && path.is_file() {
                removal.remove(path);
            }
        }
        removal
    }

    /// Start of the names `crate::updater` gives its temp files, which sit
    /// beside [`Self::legacy_path`].
    fn staged_prefix(&self) -> String {
        format!(".{}.{EXTENSION}.", self.stem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("uplink-enrich-versions-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn db(&self) -> VersionedDatabase {
            VersionedDatabase::new(&self.0, "dbip-city-lite")
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn copy_city(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::copy(fixture("GeoIP2-City-Test.mmdb"), &path).unwrap();
            path
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn versions_are_parsed_from_this_databases_names_only() {
        let db = VersionedDatabase::new("geoip", "dbip-city-lite");
        let version = |name: &str| db.version_of(Path::new(name));
        assert_eq!(version("dbip-city-lite.mmdb"), Some(LEGACY_VERSION));
        assert_eq!(version("dbip-city-lite-42.mmdb"), Some(42));
        assert_eq!(version("dbip-asn-lite-42.mmdb"), None);
        assert_eq!(version("dbip-city-lite-.mmdb"), None);
        assert_eq!(version("dbip-city-lite-4a.mmdb"), None);
        assert_eq!(version("dbip-city-lite-+4.mmdb"), None);
        assert_eq!(version("dbip-city-lite-42.mmdb.gz"), None);
        assert_eq!(version(".dbip-city-lite.mmdb.tmp-1"), None);
        assert_eq!(
            db.version_path(7),
            Path::new("geoip").join("dbip-city-lite-7.mmdb")
        );
    }

    #[test]
    fn installed_versions_sort_numerically_newest_first() {
        let dir = Dir::new();
        dir.write("dbip-city-lite.mmdb", b"x");
        dir.write("dbip-city-lite-9.mmdb", b"x");
        dir.write("dbip-city-lite-10.mmdb", b"x");
        dir.write("dbip-asn-lite-11.mmdb", b"x");
        dir.write(".dbip-city-lite.mmdb.tmp-1", b"x");

        let versions: Vec<u64> = dir.db().installed().iter().map(|v| v.version).collect();

        assert_eq!(versions, [10, 9, LEGACY_VERSION]);
    }

    #[test]
    fn the_next_version_is_above_every_installed_one_even_ahead_of_the_clock() {
        let dir = Dir::new();
        assert!(dir.db().next_version() > LEGACY_VERSION);

        let ahead = u64::MAX - 1;
        dir.write(&format!("dbip-city-lite-{ahead}.mmdb"), b"x");
        assert_eq!(dir.db().next_version(), u64::MAX);
    }

    #[test]
    fn the_newest_version_that_opens_is_used_and_newer_broken_ones_are_reported() {
        let dir = Dir::new();
        dir.copy_city("dbip-city-lite.mmdb");
        let good = dir.copy_city("dbip-city-lite-5.mmdb");
        dir.write("dbip-city-lite-6.mmdb", b"not a database");

        let opened = dir.db().open_newest().unwrap().expect("version 5 opens");

        assert_eq!(opened.installed.path, good);
        assert_eq!(opened.skipped.len(), 1);
    }

    #[test]
    fn no_versions_open_to_none_and_only_broken_ones_to_an_error() {
        let dir = Dir::new();
        assert!(dir.db().open_newest().unwrap().is_none());

        dir.write("dbip-city-lite-3.mmdb", b"not a database");
        assert!(dir.db().open_newest().is_err());
    }

    #[test]
    fn older_versions_are_removed_and_the_one_in_use_and_newer_ones_kept() {
        let dir = Dir::new();
        dir.write("dbip-city-lite.mmdb", b"x");
        dir.write("dbip-city-lite-4.mmdb", b"x");
        let in_use = dir.write("dbip-city-lite-5.mmdb", b"x");
        dir.write("dbip-city-lite-6.mmdb", b"x");
        dir.write("dbip-asn-lite-1.mmdb", b"x");

        let removal = dir.db().remove_older_than(&in_use);

        assert_eq!(removal.removed.len(), 2, "{removal:?}");
        assert!(removal.failed.is_empty(), "{removal:?}");
        assert_eq!(
            dir.names(),
            [
                "dbip-asn-lite-1.mmdb",
                "dbip-city-lite-5.mmdb",
                "dbip-city-lite-6.mmdb"
            ]
        );
    }

    #[test]
    fn a_path_that_is_not_a_version_removes_nothing() {
        let dir = Dir::new();
        dir.write("dbip-city-lite-4.mmdb", b"x");
        let removal = dir.db().remove_older_than(&dir.0.join("other.mmdb"));
        assert!(removal.removed.is_empty());
        assert_eq!(dir.names(), ["dbip-city-lite-4.mmdb"]);
    }

    #[test]
    fn staged_leftovers_of_this_database_are_removed() {
        let dir = Dir::new();
        dir.write(".dbip-city-lite.mmdb.download-1", b"x");
        dir.write(".dbip-city-lite.mmdb.tmp-2", b"x");
        dir.write(".dbip-asn-lite.mmdb.tmp-3", b"x");
        dir.write(".hidden", b"x");
        dir.write("dbip-city-lite-1.mmdb", b"x");

        let removal = dir.db().remove_staged();

        assert_eq!(removal.removed.len(), 2, "{removal:?}");
        assert_eq!(
            dir.names(),
            [
                ".dbip-asn-lite.mmdb.tmp-3",
                ".hidden",
                "dbip-city-lite-1.mmdb"
            ]
        );
    }

    /// The case versioning exists for: a mapped file is never replaced, so an
    /// install next to it works on every platform, and the old mapping keeps
    /// answering until it is dropped.
    #[test]
    fn a_new_version_installs_beside_a_mapped_one() {
        let dir = Dir::new();
        let db = dir.db();
        let old = dir.copy_city(&format!("dbip-city-lite-{}.mmdb", db.next_version()));
        let mapped =
            crate::GeoIpResolver::from_databases(Some(GeoIpDatabase::open(&old).unwrap()), None);

        let next = db.version_path(db.next_version());
        let staged = dir.copy_city(".dbip-city-lite.mmdb.tmp-1");
        std::fs::rename(&staged, &next).unwrap();

        assert_ne!(next, old);
        assert_eq!(db.open_newest().unwrap().unwrap().installed.path, next);
        let record = mapped.lookup("89.160.20.112".parse().unwrap());
        assert!(record.city.is_some());
    }
}
