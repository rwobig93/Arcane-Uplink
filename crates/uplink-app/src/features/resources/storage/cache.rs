//! The Storage tab's saved scans: the last completed scan of each volume,
//! kept per user under the app cache folder so the tab reopens instantly.
//! Scans taken with administrator rights are never saved, and an elevated
//! app never reads saved scans.

use std::path::PathBuf;
use std::time::Duration;

use uplink_osops::scan::persist::{current_user_id, CachedScan, PersistError, ScanCache};
use uplink_osops::scan::{process_elevated, ScanReport, ScanTree};

/// Saved scans of volumes not seen for this long are removed.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Shown instead of a save when the scan or the app is elevated.
pub const ELEVATED_NOTE: &str = "Results from administrator scans are not saved";
/// Toast after a saved scan could not be read.
pub const CORRUPT_TOAST: &str = "Saved results could not be read; scan again";
/// Shown when a scan is too large to keep.
pub const TOO_LARGE_NOTE: &str = "Not saved: too large to keep";

/// What loading a volume's saved scan found.
#[derive(Debug)]
pub enum CacheLoad {
    Loaded(Box<CachedScan>),
    /// Nothing saved (or a file for another user or format, now removed).
    Missing,
    /// The file was damaged and has been removed; show [`CORRUPT_TOAST`].
    Corrupt,
    /// The app runs elevated and does not read saved scans.
    Elevated,
    Failed(String),
}

/// What saving a completed scan did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheSave {
    Saved,
    /// Not saved, with the sentence the tab shows.
    NotSaved(String),
}

#[derive(Debug, Clone)]
pub struct StorageCache {
    inner: ScanCache,
    elevated: bool,
}

impl StorageCache {
    /// The signed-in user's cache under `<cache dir>/dev.arcaneuplink.app/storage`.
    pub fn for_current_user() -> Option<Self> {
        let dir = uplink_host::paths::app_cache_dir()?.join("storage");
        Some(Self::with(dir, current_user_id(), process_elevated()))
    }

    /// A cache in `dir` for `user_id`, with the elevation probe's answer.
    pub fn with(dir: PathBuf, user_id: String, elevated: bool) -> Self {
        Self {
            inner: ScanCache::new(dir, user_id, elevated),
            elevated,
        }
    }

    /// Blocking: run on a blocking task when the tab first becomes visible.
    pub fn load(&self, volume_id: &str) -> CacheLoad {
        if self.elevated {
            return CacheLoad::Elevated;
        }
        match self.inner.load(volume_id) {
            Ok(Some(scan)) => CacheLoad::Loaded(Box::new(scan)),
            Ok(None) => CacheLoad::Missing,
            Err(PersistError::Corrupt) => CacheLoad::Corrupt,
            Err(error) => CacheLoad::Failed(error.to_string()),
        }
    }

    /// Blocking: saves a completed, unelevated scan.
    pub fn save(&self, volume_id: &str, tree: &ScanTree, report: &ScanReport) -> CacheSave {
        match self.inner.save(volume_id, tree, report) {
            Ok(()) => CacheSave::Saved,
            Err(PersistError::Elevated) => CacheSave::NotSaved(ELEVATED_NOTE.into()),
            Err(PersistError::TooLarge) => {
                tracing::info!("storage scan not saved: larger than the cache limit");
                CacheSave::NotSaved(TOO_LARGE_NOTE.into())
            }
            Err(error) => {
                tracing::warn!(%error, "storage scan not saved");
                CacheSave::NotSaved(format!("Not saved: {error}"))
            }
        }
    }

    /// Removes saved scans of volumes absent for [`RETENTION`].
    pub fn prune(&self, present_volume_ids: &[String]) {
        self.inner.prune(present_volume_ids, RETENTION);
    }

    /// Removes every saved scan (Settings, "Reset preferences").
    pub fn clear_all(&self) -> std::io::Result<()> {
        self.inner.clear_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use uplink_osops::scan::{BuildLimits, DirFlags, FileFlags, ScanTreeBuilder};

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp/app-tests/storage-cache")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tree() -> ScanTree {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 1,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new("C:\\"), "vol");
        let dir = builder.add_dir(
            root,
            &uplink_osops::scan::model::units_from_str("Users"),
            DirFlags::empty(),
        );
        builder.add_file(
            dir,
            &uplink_osops::scan::model::units_from_str("a.iso"),
            4096,
            4000,
            FileFlags::empty(),
        );
        builder.finish()
    }

    #[test]
    fn saved_scans_load_back() {
        let cache = StorageCache::with(scratch("round-trip"), "me".into(), false);
        assert_eq!(
            cache.save("vol", &tree(), &ScanReport::default()),
            CacheSave::Saved
        );
        match cache.load("vol") {
            CacheLoad::Loaded(scan) => assert_eq!(scan.tree.totals(), tree().totals()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_elevated_app_neither_saves_nor_loads() {
        let dir = scratch("elevated");
        StorageCache::with(dir.clone(), "me".into(), false).save(
            "vol",
            &tree(),
            &ScanReport::default(),
        );
        let elevated = StorageCache::with(dir, "me".into(), true);
        assert!(matches!(elevated.load("vol"), CacheLoad::Elevated));
        assert_eq!(
            elevated.save("vol", &tree(), &ScanReport::default()),
            CacheSave::NotSaved(ELEVATED_NOTE.into())
        );
    }

    #[test]
    fn a_damaged_file_reports_the_toast_path() {
        let dir = scratch("corrupt");
        let cache = StorageCache::with(dir.clone(), "me".into(), false);
        cache.save("vol", &tree(), &ScanReport::default());
        let file = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        assert!(matches!(cache.load("vol"), CacheLoad::Corrupt));
        assert!(matches!(cache.load("vol"), CacheLoad::Missing));
    }

    #[test]
    fn clear_all_empties_the_cache() {
        let dir = scratch("clear");
        let cache = StorageCache::with(dir, "me".into(), false);
        cache.save("vol", &tree(), &ScanReport::default());
        cache.clear_all().unwrap();
        assert!(matches!(cache.load("vol"), CacheLoad::Missing));
    }
}
