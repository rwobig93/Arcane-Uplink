//! Windows: directories written by the LocalSystem service (logs) must not
//! be pre-creatable or writable by unprivileged users - otherwise a user
//! could plant a hard link / junction / symlink and redirect SYSTEM's writes
//! to an arbitrary file (a classic local privilege escalation).
//!
//! [`ensure_secure_directory`] guarantees the directory:
//! - is a real directory (not a reparse point),
//! - is owned by SYSTEM or Administrators (anything else is renamed aside to
//!   `<name>.untrusted-<unix-secs>` and recreated),
//! - carries a protected DACL: SYSTEM/Administrators full control and nothing
//!   else, inherited by children,
//! - holds no database, settings or GeoIP data with another owner: a trusted
//!   directory can still contain files planted before it was taken over
//!   ([`LOADED_ENTRIES`]). Those are renamed aside the same way.
//!
//! Any failure is returned so the service refuses to start rather than
//! writing into an untrusted location.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use uplink_proto::transport::policy::{SID_BUILTIN_ADMINISTRATORS, SID_LOCAL_SYSTEM};
use uplink_proto::transport::windows::{file_security, set_protected_dacl, SecurityDescriptor};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, GetFileAttributesW, MoveFileExW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, INVALID_FILE_ATTRIBUTES, MOVE_FILE_FLAGS,
};

/// SYSTEM + Administrators full control only; inherited by files and
/// subdirectories; protected from the parent's ACEs.
///
/// Built-in Users deliberately get *no* ACE (review finding M1/F5): the
/// monitoring database and logs under this root hold process names and image
/// paths, per-app remote endpoints, installed packages, alert history and the
/// actions log. A `BU` read ACE let any local user read all of it straight off
/// disk, bypassing the IPC tier check. Reads now go through the agent.
pub const SECURE_DIRECTORY_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

const DATABASE: &str = "store.db";
/// Files SQLite reads together with the database.
const DATABASE_SIDECARS: [&str; 3] = ["store.db-wal", "store.db-shm", "store.db-journal"];
/// Directories the agent imports or loads data from.
const LOADED_ENTRIES: [&str; 2] = ["settings", "geoip"];

pub fn trusted_directory_owner(owner_sid: &str) -> bool {
    owner_sid == SID_LOCAL_SYSTEM || owner_sid == SID_BUILTIN_ADMINISTRATORS
}

/// Whether `path` is a real directory (not a reparse point) owned by SYSTEM
/// or Administrators - the two conditions [`ensure_secure_directory`] accepts
/// before it re-secures a directory in place.
///
/// Exposed for callers that must *read or write* inside a privileged location
/// without owning its lifecycle, such as the update installer. Existence is not
/// evidence of trust:
/// `%ProgramData%` grants `Users` create-folder with `CREATOR OWNER` inherit,
/// so on a machine where the agent has never installed, an unprivileged user
/// can pre-create the directory or plant a junction and redirect a privileged
/// write. The reparse-point test is the half that catches the junction -
/// `GetNamedSecurityInfoW` follows one, so an owner check alone would happily
/// report the *target's* (possibly trusted) owner.
///
/// Errors only when `path` cannot be inspected at all; a missing path is an
/// error, not `false`, so a caller can tell the two apart.
pub fn is_trusted_directory(path: &Path) -> io::Result<bool> {
    let wide = to_wide(path);
    // SAFETY: `wide` is NUL-terminated.
    let attributes = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
        || attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    {
        return Ok(false);
    }
    Ok(trusted_directory_owner(&file_security(path)?.0))
}

/// Rights that let a principal alter a directory or what runs from it: write
/// data / add file, append data / add subdirectory, delete child, `DELETE`,
/// `WRITE_DAC`, `WRITE_OWNER`, and the generic write/all bits.
const MODIFY_MASK: u32 = 0x0000_0002
    | 0x0000_0004
    | 0x0000_0040
    | 0x0001_0000
    | 0x0004_0000
    | 0x0008_0000
    | 0x4000_0000
    | 0x1000_0000;

/// `CREATOR OWNER`: only ever resolves to the (administrator) creator of
/// files the installer writes.
const SID_CREATOR_OWNER: &str = "S-1-3-0";
/// Service SIDs such as `NT SERVICE\TrustedInstaller` (`S-1-5-80-*`).
const SERVICE_SID_PREFIX: &str = "S-1-5-80-";

fn is_administrative_sid(sid: &str) -> bool {
    sid == SID_LOCAL_SYSTEM
        || sid == SID_BUILTIN_ADMINISTRATORS
        || sid == SID_CREATOR_OWNER
        || sid.starts_with(SERVICE_SID_PREFIX)
}

/// Whether any allow ACE on `path` grants a modify right to a principal other
/// than SYSTEM, Administrators, `CREATOR OWNER` or a service SID. Deny ACEs
/// are ignored, so this errs towards reporting a directory as writable.
pub fn is_writable_by_non_administrators(path: &Path) -> io::Result<bool> {
    let (_, dacl) = file_security(path)?;
    Ok(dacl.aces.iter().any(|ace| {
        ace.ace_type == 0 && ace.mask & MODIFY_MASK != 0 && !is_administrative_sid(&ace.sid)
    }))
}

fn to_wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn quarantine_path(path: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".untrusted-{secs}"));
    path.with_file_name(name)
}

/// Secures `root\components[0]\components[1]...`, component by component.
/// `root` itself must already be a trusted system location (e.g.
/// `%ProgramData%`).
pub fn ensure_secure_directory_chain(root: &Path, components: &[&str]) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in components {
        path.push(component);
        ensure_secure_directory(&path)?;
    }
    Ok(path)
}

fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let quarantine = quarantine_path(path);
    let from = to_wide(path);
    let to = to_wide(&quarantine);
    // SAFETY: both strings are NUL-terminated. Renames the entry itself
    // (reparse points are not followed by MoveFileEx).
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
        .map_err(io::Error::from)?;
    }
    Ok(quarantine)
}

/// `None` when nothing exists at `path`, otherwise whether it is a real file
/// or directory with a trusted owner. An owner the access rules hide counts as
/// untrusted; any other failure is an error, so that a passing read error
/// never moves good data aside.
fn entry_is_trusted(path: &Path, trusted: &dyn Fn(&str) -> bool) -> io::Result<Option<bool>> {
    use std::os::windows::fs::MetadataExt as _;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(Some(false));
    }
    match file_security(path) {
        Ok((owner, _)) => Ok(Some(trusted(&owner))),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => Ok(Some(false)),
        // SQLite may remove a sidecar file between the two calls.
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Renames aside what the agent would load from `dir` but somebody other than
/// a trusted owner created. The database takes its sidecar files along, since
/// they only make sense together.
fn quarantine_untrusted_entries(dir: &Path, trusted: &dyn Fn(&str) -> bool) -> io::Result<()> {
    let database = entry_is_trusted(&dir.join(DATABASE), trusted)?;
    for name in std::iter::once(DATABASE)
        .chain(DATABASE_SIDECARS)
        .chain(LOADED_ENTRIES)
    {
        let path = dir.join(name);
        let with_database = database == Some(false) && DATABASE_SIDECARS.contains(&name);
        match entry_is_trusted(&path, trusted)? {
            None => continue,
            Some(true) if !with_database => continue,
            Some(_) => {}
        }
        let quarantine = move_aside(&path)?;
        tracing::warn!(
            path = %path.display(),
            quarantine = %quarantine.display(),
            "data not created by the agent; moved it aside"
        );
    }
    Ok(())
}

pub fn ensure_secure_directory(path: &Path) -> io::Result<()> {
    let descriptor = SecurityDescriptor::from_sddl(SECURE_DIRECTORY_SDDL)?;
    let wide = to_wide(path);
    // SAFETY: `wide` is NUL-terminated.
    let attributes = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };

    if attributes != INVALID_FILE_ATTRIBUTES {
        let is_reparse_point = attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
        let is_directory = attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let owner = if is_reparse_point {
            None
        } else {
            Some(file_security(path)?.0)
        };
        if is_directory
            && !is_reparse_point
            && owner.as_deref().is_some_and(trusted_directory_owner)
        {
            set_protected_dacl(path, &descriptor)?;
            return quarantine_untrusted_entries(path, &trusted_directory_owner);
        }

        let quarantine = move_aside(path)?;
        tracing::warn!(
            path = %path.display(),
            quarantine = %quarantine.display(),
            ?owner,
            is_reparse_point,
            is_directory,
            "untrusted directory in privileged location; moved it aside"
        );
    }

    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.as_raw().0,
        bInheritHandle: BOOL(0),
    };
    // SAFETY: `wide` is NUL-terminated and `attributes` outlives the call.
    // Fails (ERROR_ALREADY_EXISTS) if someone raced us to create it, which is
    // reported instead of trusting that directory.
    unsafe { CreateDirectoryW(PCWSTR(wide.as_ptr()), Some(&attributes)).map_err(io::Error::from) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory the running (unelevated) test user created is not a
    /// trusted one, and neither is a path that does not exist as a plain
    /// directory.
    #[test]
    fn a_user_owned_directory_is_not_a_trusted_directory() {
        let base = std::env::temp_dir().join(format!("uplink-trusted-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let owner = file_security(&base).unwrap().0;
        assert_eq!(
            is_trusted_directory(&base).unwrap(),
            trusted_directory_owner(&owner),
            "trust must follow the owner, not the directory's existence"
        );

        // A file is not a directory, and a missing path is an error.
        let file = base.join("not-a-directory");
        std::fs::write(&file, b"x").unwrap();
        assert!(!is_trusted_directory(&file).unwrap());
        assert!(is_trusted_directory(&base.join("absent")).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_directory_granting_users_write_is_writable_by_non_administrators() {
        let base = std::env::temp_dir().join(format!("uplink-writable-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let cases = [
            // Users read+execute only: the hardened install directory.
            (
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)",
                false,
            ),
            // Users modify: what a non-default path inherits from `C:\`.
            (
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)",
                true,
            ),
            // Authenticated Users create-file only.
            (
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x100002;;;AU)",
                true,
            ),
            // CREATOR OWNER full control is how Program Files looks.
            (
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICIIO;FA;;;CO)(A;OICI;0x1200a9;;;BU)",
                false,
            ),
        ];
        for (sddl, writable) in cases {
            let descriptor = SecurityDescriptor::from_sddl(sddl).unwrap();
            set_protected_dacl(&base, &descriptor).unwrap();
            assert_eq!(
                is_writable_by_non_administrators(&base).unwrap(),
                writable,
                "{sddl}"
            );
        }
        assert!(is_writable_by_non_administrators(&base.join("absent")).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    fn data_dir_with_every_entry(dir: &Path) {
        for name in std::iter::once(DATABASE).chain(DATABASE_SIDECARS) {
            std::fs::write(dir.join(name), name).unwrap();
        }
        for name in LOADED_ENTRIES {
            std::fs::create_dir(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("data"), name).unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn data_with_a_trusted_owner_stays_in_place() {
        let dir = tempfile::tempdir().unwrap();
        quarantine_untrusted_entries(dir.path(), &|_| false).expect("nothing to check");

        data_dir_with_every_entry(dir.path());
        let before = names(dir.path());
        let me = file_security(&dir.path().join(DATABASE)).unwrap().0;
        quarantine_untrusted_entries(dir.path(), &|owner| owner == me).unwrap();
        assert_eq!(names(dir.path()), before);
    }

    #[test]
    fn planted_data_is_moved_aside_with_its_content() {
        let dir = tempfile::tempdir().unwrap();
        data_dir_with_every_entry(dir.path());
        quarantine_untrusted_entries(dir.path(), &|_| false).unwrap();

        let left = names(dir.path());
        for name in std::iter::once(DATABASE)
            .chain(DATABASE_SIDECARS)
            .chain(LOADED_ENTRIES)
        {
            assert!(!dir.path().join(name).exists(), "{name} must be moved");
            let aside = left
                .iter()
                .find(|entry| entry.starts_with(&format!("{name}.untrusted-")))
                .unwrap_or_else(|| panic!("{name} must be kept: {left:?}"));
            let aside = dir.path().join(aside);
            let kept = if aside.is_dir() {
                aside.join("data")
            } else {
                aside
            };
            assert_eq!(std::fs::read_to_string(kept).unwrap(), name);
        }
        assert!(dir.path().join("notes.txt").exists());
    }

    #[test]
    fn a_linked_entry_is_moved_aside_whoever_owns_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("data"), b"x").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.path().join("settings"))
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        quarantine_untrusted_entries(dir.path(), &|_| true).unwrap();
        assert!(!dir.path().join("settings").exists());
        assert!(target.join("data").exists(), "the target is untouched");
    }

    #[test]
    fn only_system_and_administrators_are_trusted_owners() {
        assert!(trusted_directory_owner("S-1-5-18"));
        assert!(trusted_directory_owner("S-1-5-32-544"));
        assert!(!trusted_directory_owner("S-1-5-32-545"));
        assert!(!trusted_directory_owner("S-1-5-21-1-2-3-1001"));
    }

    /// The secured directory grants nothing to the (unelevated) process that
    /// created it, so the test hands itself access back before deleting its
    /// own temp tree. Only the owner's implicit `WRITE_DAC` makes this
    /// possible - which is exactly the access a standard user has to the
    /// agent's real directories: none, since those are owned by SYSTEM.
    fn reclaim_and_remove(base: &Path) {
        let entries = std::fs::read_dir(base)
            .map(|dir| dir.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_else(|_| Vec::new());
        for path in entries {
            if let Ok(descriptor) = SecurityDescriptor::from_sddl("D:(A;OICI;FA;;;WD)") {
                let _ = set_protected_dacl(&path, &descriptor);
            }
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn creates_protected_directory_and_quarantines_untrusted_owner() {
        let base = std::env::temp_dir().join(format!("uplink-secure-dir-{}", std::process::id()));
        reclaim_and_remove(&base);
        std::fs::create_dir_all(&base).unwrap();

        let secured = ensure_secure_directory_chain(&base, &["logs"]).unwrap();
        let (owner, dacl) = file_security(&secured).unwrap();
        assert!(dacl.protected);
        let aces: Vec<(String, u32, u8)> = dacl
            .aces
            .iter()
            .map(|a| (a.sid.clone(), a.mask, a.flags))
            .collect();
        assert_eq!(
            aces,
            vec![
                ("S-1-5-18".to_string(), 0x001f_01ff, 0x3),
                ("S-1-5-32-544".to_string(), 0x001f_01ff, 0x3),
            ],
            "SYSTEM and Administrators only - Built-in Users (S-1-5-32-545) must have no ACE"
        );
        assert!(
            !aces.iter().any(|(sid, _, _)| sid == "S-1-5-32-545"),
            "a Built-in Users ACE would expose the store and logs to every local user"
        );

        // Second pass. An elevated/SYSTEM run owns the directory as
        // Administrators and re-secures it in place. A non-elevated run owns
        // it as itself - untrusted - so it must be moved aside; since dropping
        // the `BU` ACE the DACL grants that user nothing, so Windows refuses
        // the rename and the call fails closed rather than proceeding with an
        // untrusted directory. Either way it is never left unprotected.
        let resecured = ensure_secure_directory(&secured);
        let quarantined = std::fs::read_dir(&base)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("logs.untrusted-")
            });
        if trusted_directory_owner(&owner) {
            resecured.expect("a trusted owner is re-secured in place");
            assert!(!quarantined, "a trusted directory is not moved aside");
        } else {
            assert!(
                resecured.is_err(),
                "a standard user must not be able to move aside or recreate a directory whose \
                 DACL excludes it; the service (SYSTEM) is the only caller that can"
            );
            assert!(!quarantined);
        }
        assert!(file_security(&secured).unwrap().1.protected);

        reclaim_and_remove(&base);
    }
}
