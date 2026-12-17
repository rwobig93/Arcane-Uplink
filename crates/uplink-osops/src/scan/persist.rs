//! Saving the last scan of a volume per user, so the Storage tab can open
//! instantly. Files hold file names, so they are written only for scans
//! taken without elevation, never read by an elevated process, tied to
//! one user and one OS, size-capped, and written atomically without
//! following links.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::model::ScanTree;
use super::progress::ScanReport;

pub const MAGIC: [u8; 4] = *b"AUSC";
pub const FORMAT: u16 = 2;
/// Trees that encode larger than this are not saved.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const EXTENSION: &str = "scan";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHeader {
    pub os: String,
    pub volume_id: String,
    pub roots: Vec<String>,
    pub scanned_at_ms: u64,
    pub elapsed_ms: u64,
    pub entries: u64,
    pub user_id: String,
    /// `(allocated, logical)` totals.
    pub size_mode_totals: (u64, u64),
}

/// A scan read back from disk.
#[derive(Debug, Clone)]
pub struct CachedScan {
    pub header: CacheHeader,
    pub tree: ScanTree,
    pub report: ScanReport,
}

#[derive(Debug, thiserror::Error)]
pub enum PersistError {
    #[error("Results from administrator scans are not saved")]
    Elevated,
    #[error("Not saved: too large to keep")]
    TooLarge,
    #[error("the saved file belongs to another user, OS or format")]
    Mismatch,
    #[error("Saved results could not be read; scan again")]
    Corrupt,
    #[error("the cache path is a link and was not used")]
    Link,
    #[error("the cache could not be written: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Serialize)]
struct BodyRef<'a> {
    tree: &'a ScanTree,
    report: &'a ScanReport,
}

#[derive(Deserialize)]
struct Body {
    tree: ScanTree,
    report: ScanReport,
}

pub fn current_os() -> &'static str {
    std::env::consts::OS
}

impl ScanTree {
    /// Encodes the tree with its header: magic, format, header length,
    /// MessagePack header, MessagePack body.
    pub fn to_writer(
        &self,
        header: &CacheHeader,
        report: &ScanReport,
        mut writer: impl Write,
    ) -> Result<(), PersistError> {
        let bytes = encode(self, header, report)?;
        writer.write_all(&bytes)?;
        Ok(())
    }

    /// Decodes a file written by [`Self::to_writer`] for `os` and
    /// `user_id`.
    pub fn from_reader(
        reader: impl Read,
        os: &str,
        user_id: &str,
    ) -> Result<CachedScan, PersistError> {
        let mut bytes = Vec::new();
        reader
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        decode(&bytes, os, user_id)
    }
}

fn encode(
    tree: &ScanTree,
    header: &CacheHeader,
    report: &ScanReport,
) -> Result<Vec<u8>, PersistError> {
    let header_bytes = rmp_serde::to_vec_named(header).map_err(|_| PersistError::Corrupt)?;
    let body = rmp_serde::to_vec(&BodyRef { tree, report }).map_err(|_| PersistError::Corrupt)?;
    let mut out = Vec::with_capacity(10 + header_bytes.len() + body.len());
    out.extend(MAGIC);
    out.extend(FORMAT.to_le_bytes());
    out.extend((header_bytes.len() as u32).to_le_bytes());
    out.extend(header_bytes);
    out.extend(body);
    if out.len() > MAX_FILE_BYTES {
        return Err(PersistError::TooLarge);
    }
    Ok(out)
}

fn decode(bytes: &[u8], os: &str, user_id: &str) -> Result<CachedScan, PersistError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(PersistError::TooLarge);
    }
    if bytes.len() < 10 || bytes[..4] != MAGIC {
        return Err(PersistError::Mismatch);
    }
    if u16::from_le_bytes([bytes[4], bytes[5]]) != FORMAT {
        return Err(PersistError::Mismatch);
    }
    let header_len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
    if header_len > MAX_HEADER_BYTES || 10 + header_len > bytes.len() {
        return Err(PersistError::Corrupt);
    }
    let header: CacheHeader =
        rmp_serde::from_slice(&bytes[10..10 + header_len]).map_err(|_| PersistError::Corrupt)?;
    if header.os != os || header.user_id != user_id {
        return Err(PersistError::Mismatch);
    }
    let body: Body =
        rmp_serde::from_slice(&bytes[10 + header_len..]).map_err(|_| PersistError::Corrupt)?;
    let mut tree = body.tree;
    if !tree.validate() {
        return Err(PersistError::Corrupt);
    }
    tree.after_deserialize();
    Ok(CachedScan {
        header,
        tree,
        report: body.report,
    })
}

/// FNV-1a of the volume id, so file names carry no path text.
pub fn volume_file_stem(volume_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in volume_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// One user's saved scans in one folder.
#[derive(Debug, Clone)]
pub struct ScanCache {
    dir: PathBuf,
    user_id: String,
    elevated: bool,
}

impl ScanCache {
    /// `elevated` comes from the caller's elevation probe; an elevated
    /// process neither saves nor loads.
    pub fn new(dir: impl Into<PathBuf>, user_id: impl Into<String>, elevated: bool) -> Self {
        Self {
            dir: dir.into(),
            user_id: user_id.into(),
            elevated,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn file_for(&self, volume_id: &str) -> PathBuf {
        self.dir
            .join(format!("{}.{EXTENSION}", volume_file_stem(volume_id)))
    }

    /// Saves a completed walker scan. Refuses elevated scans, trees over
    /// [`MAX_FILE_BYTES`] and a link at the folder or target name.
    pub fn save(
        &self,
        volume_id: &str,
        tree: &ScanTree,
        report: &ScanReport,
    ) -> Result<(), PersistError> {
        if self.elevated || report.elevated {
            return Err(PersistError::Elevated);
        }
        let totals = tree.totals();
        let header = CacheHeader {
            os: current_os().to_string(),
            volume_id: volume_id.to_string(),
            roots: tree
                .root_ids()
                .into_iter()
                .map(|id| tree.path(id).to_string_lossy().into_owned())
                .collect(),
            scanned_at_ms: now_ms(),
            elapsed_ms: report.elapsed.as_millis() as u64,
            entries: report.entries,
            user_id: self.user_id.clone(),
            size_mode_totals: (totals.alloc, totals.logical),
        };
        let bytes = encode(tree, &header, report)?;
        std::fs::create_dir_all(&self.dir)?;
        if is_link(&self.dir) {
            return Err(PersistError::Link);
        }
        let target = self.file_for(volume_id);
        if is_link(&target) {
            return Err(PersistError::Link);
        }
        let temp = target.with_extension(format!("{EXTENSION}.tmp"));
        if std::fs::symlink_metadata(&temp).is_ok() {
            std::fs::remove_file(&temp)?;
        }
        {
            let mut file = create_no_follow(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        if let Err(error) = std::fs::rename(&temp, &target) {
            let _ = std::fs::remove_file(&temp);
            return Err(error.into());
        }
        Ok(())
    }

    /// The saved scan of a volume. A file for another user, OS or format
    /// is removed and `Ok(None)` returned; an unreadable file is removed
    /// and reported as [`PersistError::Corrupt`].
    pub fn load(&self, volume_id: &str) -> Result<Option<CachedScan>, PersistError> {
        if self.elevated {
            return Ok(None);
        }
        let target = self.file_for(volume_id);
        let Ok(metadata) = std::fs::symlink_metadata(&target) else {
            return Ok(None);
        };
        if !metadata.is_file() || is_link(&target) {
            return Err(PersistError::Link);
        }
        let result = open_no_follow(&target)
            .map_err(PersistError::from)
            .and_then(|file| ScanTree::from_reader(file, current_os(), &self.user_id));
        match result {
            Ok(scan) if scan.header.volume_id == volume_id => Ok(Some(scan)),
            Ok(_) | Err(PersistError::Mismatch) => {
                let _ = std::fs::remove_file(&target);
                Ok(None)
            }
            Err(PersistError::Corrupt | PersistError::TooLarge) => {
                let _ = std::fs::remove_file(&target);
                Err(PersistError::Corrupt)
            }
            Err(error) => Err(error),
        }
    }

    /// Removes saved scans not written within `max_age` whose volume is not
    /// in `present` (volume ids).
    pub fn prune(&self, present: &[String], max_age: Duration) {
        let keep: Vec<String> = present
            .iter()
            .map(|id| format!("{}.{EXTENSION}", volume_file_stem(id)))
            .collect();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let cutoff = SystemTime::now().checked_sub(max_age);
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ours = name.ends_with(&format!(".{EXTENSION}"))
                || name.ends_with(&format!(".{EXTENSION}.tmp"));
            if !ours || keep.contains(&name) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .zip(cutoff)
                .is_some_and(|(modified, cutoff)| modified < cutoff);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Removes every saved scan.
    pub fn clear_all(&self) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(&format!(".{EXTENSION}"))
                || name.ends_with(&format!(".{EXTENSION}.tmp"))
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A symlink, junction or other reparse point.
fn is_link(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn create_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    no_follow(&mut options);
    options.open(path)
}

fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    options.open(path)
}

fn no_follow(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT
        options.custom_flags(0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc_o_nofollow());
    }
}

#[cfg(unix)]
fn libc_o_nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

/// The signed-in user's id: the SID bytes in hex on Windows, the uid
/// elsewhere.
pub fn current_user_id() -> String {
    #[cfg(windows)]
    {
        windows_user::sid_hex().unwrap_or_default()
    }
    #[cfg(unix)]
    {
        rustix::process::getuid().as_raw().to_string()
    }
}

#[cfg(windows)]
mod windows_user {
    use std::ffi::c_void;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::{
        GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use crate::win::OwnedHandle;

    pub(super) fn sid_hex() -> Option<String> {
        let mut token = HANDLE::default();
        // SAFETY: out parameter for the token handle.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
        let token = OwnedHandle::new(token);
        let mut buffer = vec![0u64; 64];
        let mut returned = 0u32;
        // SAFETY: the out buffer is passed with its byte length.
        unsafe {
            GetTokenInformation(
                token.raw(),
                TokenUser,
                Some(buffer.as_mut_ptr().cast::<c_void>()),
                (buffer.len() * 8) as u32,
                &mut returned,
            )
        }
        .ok()?;
        // SAFETY: the buffer starts with a TOKEN_USER filled in above.
        let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        let sid = user.User.Sid;
        // SAFETY: `sid` points into `buffer`, which is still alive.
        let len = unsafe { GetLengthSid(sid) } as usize;
        // SAFETY: the SID is `len` bytes long.
        let bytes = unsafe { std::slice::from_raw_parts(sid.0.cast::<u8>(), len) };
        Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::model::{units_from_str, BuildLimits, DirFlags, FileFlags, ScanTreeBuilder};

    fn sample() -> ScanTree {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 10,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new("vol-root"), "vol");
        let a = builder.add_dir(root, &units_from_str("a"), DirFlags::UNREADABLE);
        let b = builder.add_dir(root, &units_from_str("b"), DirFlags::empty());
        builder.add_file(b, &units_from_str("big.iso"), 4096, 4000, FileFlags::SPARSE);
        builder.add_file(a, &units_from_str("tiny"), 1, 1, FileFlags::empty());
        #[cfg(windows)]
        builder.add_dir(root, &[0xD800, b'x' as u16], DirFlags::empty());
        #[cfg(not(windows))]
        builder.add_dir(root, &[0xFF, b'x'], DirFlags::empty());
        builder.finish()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp/osops-tests/persist")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trip_keeps_totals_flags_files_and_exact_names() {
        let tree = sample();
        let cache = ScanCache::new(scratch("round-trip"), "user-1", false);
        cache.save("vol", &tree, &ScanReport::default()).unwrap();
        let loaded = cache.load("vol").unwrap().unwrap();
        assert_eq!(loaded.tree.snapshot(), tree.snapshot());
        let names: Vec<Vec<_>> = loaded
            .tree
            .children(loaded.tree.root_ids()[0])
            .into_iter()
            .map(|id| loaded.tree.name(id).to_vec())
            .collect();
        let originals: Vec<Vec<_>> = tree
            .children(tree.root_ids()[0])
            .into_iter()
            .map(|id| tree.name(id).to_vec())
            .collect();
        assert_eq!(names, originals);
        assert_eq!(loaded.header.size_mode_totals, (4097, 4001));
        assert_eq!(loaded.tree.ext_stats(None), tree.ext_stats(None));
    }

    #[test]
    fn other_users_formats_and_magic_are_ignored_and_removed() {
        let dir = scratch("mismatch");
        let writer = ScanCache::new(&dir, "user-1", false);
        writer
            .save("vol", &sample(), &ScanReport::default())
            .unwrap();
        let other_user = ScanCache::new(&dir, "user-2", false);
        assert!(other_user.load("vol").unwrap().is_none());
        assert!(!other_user.file_for("vol").exists());

        writer
            .save("vol", &sample(), &ScanReport::default())
            .unwrap();
        let path = writer.file_for("vol");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[4] = 9;
        std::fs::write(&path, &bytes).unwrap();
        assert!(writer.load("vol").unwrap().is_none());
        assert!(!path.exists());

        std::fs::write(&path, b"NOPE-not-a-cache").unwrap();
        assert!(writer.load("vol").unwrap().is_none());
    }

    #[test]
    fn truncated_files_are_corrupt_and_removed() {
        let dir = scratch("truncated");
        let cache = ScanCache::new(&dir, "u", false);
        cache
            .save("vol", &sample(), &ScanReport::default())
            .unwrap();
        let path = cache.file_for("vol");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 7]).unwrap();
        assert!(matches!(cache.load("vol"), Err(PersistError::Corrupt)));
        assert!(!path.exists());
    }

    #[test]
    fn elevated_processes_and_scans_are_never_saved_or_loaded() {
        let dir = scratch("elevated");
        let normal = ScanCache::new(&dir, "u", false);
        normal
            .save("vol", &sample(), &ScanReport::default())
            .unwrap();
        let elevated = ScanCache::new(&dir, "u", true);
        assert!(matches!(
            elevated.save("vol", &sample(), &ScanReport::default()),
            Err(PersistError::Elevated)
        ));
        assert!(elevated.load("vol").unwrap().is_none());
        let report = ScanReport {
            elevated: true,
            ..ScanReport::default()
        };
        assert!(matches!(
            normal.save("vol", &sample(), &report),
            Err(PersistError::Elevated)
        ));
    }

    #[test]
    fn a_planted_link_at_the_target_is_refused() {
        let dir = scratch("link");
        let cache = ScanCache::new(&dir, "u", false);
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let target = cache.file_for("vol");
        #[cfg(windows)]
        let planted = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&target)
            .arg(&elsewhere)
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(unix)]
        let planted = std::os::unix::fs::symlink(&elsewhere, &target).is_ok();
        if !planted {
            eprintln!("skipped: could not create a link at the target name");
            return;
        }
        assert!(matches!(
            cache.save("vol", &sample(), &ScanReport::default()),
            Err(PersistError::Link)
        ));
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn oversize_trees_are_not_written() {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 0,
            notable_file_cap: 2_000_000,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new("r"), "v");
        let long = "n".repeat(200);
        for i in 0..400_000 {
            builder.add_file(
                root,
                &units_from_str(&format!("{long}{i}")),
                1,
                1,
                FileFlags::empty(),
            );
        }
        let tree = builder.finish();
        let cache = ScanCache::new(scratch("oversize"), "u", false);
        assert!(matches!(
            cache.save("vol", &tree, &ScanReport::default()),
            Err(PersistError::TooLarge)
        ));
        assert!(!cache.file_for("vol").exists());
    }

    #[test]
    fn clear_all_removes_saved_scans() {
        let dir = scratch("clear");
        let cache = ScanCache::new(&dir, "u", false);
        cache
            .save("one", &sample(), &ScanReport::default())
            .unwrap();
        cache
            .save("two", &sample(), &ScanReport::default())
            .unwrap();
        cache.clear_all().unwrap();
        assert!(cache.load("one").unwrap().is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}
