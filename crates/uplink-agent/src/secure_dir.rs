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
//!   else, inherited by children.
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

pub fn trusted_directory_owner(owner_sid: &str) -> bool {
    owner_sid == SID_LOCAL_SYSTEM || owner_sid == SID_BUILTIN_ADMINISTRATORS
}

/// Whether `path` is a real directory (not a reparse point) owned by SYSTEM
/// or Administrators - the two conditions [`ensure_secure_directory`] accepts
/// before it re-secures a directory in place.
///
/// Exposed for callers that must *read or write* inside a privileged location
/// without owning its lifecycle, such as the elevated consent helper's audit
/// log ([`crate::consent::audit`]). Existence is not evidence of trust:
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
            return set_protected_dacl(path, &descriptor);
        }

        let quarantine = quarantine_path(path);
        tracing::warn!(
            path = %path.display(),
            quarantine = %quarantine.display(),
            ?owner,
            is_reparse_point,
            is_directory,
            "untrusted directory in privileged location; moving it aside"
        );
        let quarantine_wide = to_wide(&quarantine);
        // SAFETY: both strings are NUL-terminated. Renames the entry itself
        // (reparse points are not followed by MoveFileEx).
        unsafe {
            MoveFileExW(
                PCWSTR(wide.as_ptr()),
                PCWSTR(quarantine_wide.as_ptr()),
                MOVE_FILE_FLAGS(0),
            )
            .map_err(io::Error::from)?;
        }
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
    /// directory. This is what keeps the consent audit log from being
    /// steered into a user-controlled location.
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
