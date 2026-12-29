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
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use uplink_core::build_identity::BuildIdentity;
use uplink_proto::transport::policy::{SID_BUILTIN_ADMINISTRATORS, SID_LOCAL_SYSTEM};
use uplink_proto::transport::windows::{
    file_security, open_file_owner, set_open_file_protected_dacl, SecurityDescriptor,
};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, GetFileAttributesW, MoveFileExW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    INVALID_FILE_ATTRIBUTES, MOVE_FILE_FLAGS, READ_CONTROL, WRITE_DAC,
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

/// Secures this build's data folder in `%ProgramData%` and `components` below
/// it, component by component.
pub fn ensure_secure_data_folder(components: &[&str]) -> io::Result<PathBuf> {
    let program_data =
        PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into()));
    let folder =
        ensure_secure_directory_chain(&program_data, &[BuildIdentity::current().data_folder])?;
    ensure_secure_directory_chain(&folder, components)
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

/// Opens `path`, waiting up to a second for a program that holds it in a way
/// that rules this out, such as a virus scanner or a backup.
fn open_when_free(options: &std::fs::OpenOptions, path: &Path) -> io::Result<std::fs::File> {
    const ATTEMPTS: u32 = 10;
    const PAUSE: Duration = Duration::from_millis(100);

    for _ in 1..ATTEMPTS {
        match options.open(path) {
            Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => {
                std::thread::sleep(PAUSE);
            }
            opened => return opened,
        }
    }
    options.open(path)
}

/// Checks and secures an existing directory through one handle that does not
/// follow a link, so what was checked is what is changed, whatever `path` names
/// by then.
///
/// The handle does not share delete access, which keeps the directory and its
/// parents from being renamed until the entries inside are checked too. That
/// only works because it asks for `FILE_LIST_DIRECTORY`: Windows ignores the
/// sharing mode of a handle that has only attribute and security rights.
fn secure_in_place(
    path: &Path,
    descriptor: &SecurityDescriptor,
    trusted: &dyn Fn(&str) -> bool,
) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options
        .access_mode((READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0);
    let dir = open_when_free(&options, path)?;
    let attributes = dir.metadata()?.file_attributes();
    if attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
        || attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || !trusted(&open_file_owner(&dir)?)
    {
        return Err(io::Error::other(
            "the directory was replaced while it was being secured",
        ));
    }
    set_open_file_protected_dacl(&dir, descriptor)?;
    quarantine_untrusted_entries(path, trusted)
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
            return secure_in_place(path, &descriptor, &trusted_directory_owner);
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
    use uplink_proto::transport::windows::{set_protected_dacl, DaclSummary};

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

    fn make_junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_linked_entry_is_moved_aside_whoever_owns_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("data"), b"x").unwrap();
        make_junction(&dir.path().join("settings"), &target);

        quarantine_untrusted_entries(dir.path(), &|_| true).unwrap();
        assert!(!dir.path().join("settings").exists());
        assert!(target.join("data").exists(), "the target is untouched");
    }

    /// The production entries plus one for the test user, who could not look
    /// into or delete the directory otherwise.
    fn descriptor_with_test_user() -> SecurityDescriptor {
        let me = uplink_proto::transport::windows::current_process_user_sid().unwrap();
        SecurityDescriptor::from_sddl(&format!("{SECURE_DIRECTORY_SDDL}(A;OICI;FA;;;{me})"))
            .unwrap()
    }

    /// What a swap after the first look at the path leaves behind.
    #[test]
    fn securing_in_place_refuses_a_link_and_leaves_its_target_alone() {
        const PRIVILEGE_NOT_HELD: i32 = 1314;

        let base = tempfile::tempdir().unwrap();
        let target = base.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("file"), b"x").unwrap();
        let junction = base.path().join("junction");
        make_junction(&junction, &target);
        let mut links = vec![junction];
        let symlink = base.path().join("symlink");
        match std::os::windows::fs::symlink_dir(&target, &symlink) {
            Ok(()) => links.push(symlink),
            Err(err) if err.raw_os_error() == Some(PRIVILEGE_NOT_HELD) => eprintln!(
                "SKIPPED the symlink half of securing_in_place_refuses_a_link: creating one \
                 needs Developer Mode or elevation"
            ),
            Err(err) => panic!("{err}"),
        }

        let security = || [&target, &target.join("file")].map(|p| file_security(p).unwrap());
        let before = security();
        for link in links {
            let own = file_security(&link).unwrap();
            let result = secure_in_place(&link, &descriptor_with_test_user(), &|_| true);
            assert!(result.is_err(), "{} must be refused", link.display());
            assert_eq!(file_security(&link).unwrap(), own);
            assert_eq!(security(), before);
        }
    }

    #[test]
    fn securing_in_place_refuses_an_untrusted_owner_and_a_file() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        let descriptor = descriptor_with_test_user();
        for (path, trusted) in [(base.path(), false), (&file, true)] {
            let before = file_security(path).unwrap();
            assert!(secure_in_place(path, &descriptor, &|_| trusted).is_err());
            assert_eq!(file_security(path).unwrap(), before);
        }
    }

    #[test]
    fn a_directory_held_for_a_moment_is_secured_once_it_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let holder = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY.0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(dir.path())
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(holder);
        });
        secure_in_place(dir.path(), &descriptor_with_test_user(), &|_| true).unwrap();
        release.join().unwrap();
        assert!(file_security(dir.path()).unwrap().1.protected);
    }

    /// The owner check runs between opening the directory and changing it, so
    /// it is where this test tries the swap.
    #[test]
    fn a_swap_between_check_and_change_is_blocked() {
        const SHARING_VIOLATION: i32 = 32;
        const ACCESS_DENIED: i32 = 5;

        let base = tempfile::tempdir().unwrap();
        let parent = base.path().join("parent");
        let dir = parent.join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let checked = std::cell::Cell::new(false);
        let swap = |_: &str| {
            let renamed = std::fs::rename(&dir, parent.join("away"));
            assert_eq!(renamed.unwrap_err().raw_os_error(), Some(SHARING_VIOLATION));
            assert!(std::fs::remove_dir(&dir).is_err());
            let renamed = std::fs::rename(&parent, base.path().join("away"));
            assert_eq!(renamed.unwrap_err().raw_os_error(), Some(ACCESS_DENIED));
            checked.set(true);
            true
        };

        secure_in_place(&dir, &descriptor_with_test_user(), &swap).unwrap();
        assert!(checked.get());
        assert!(file_security(&dir).unwrap().1.protected);
        std::fs::rename(&parent, base.path().join("away")).expect("released afterwards");
    }

    /// Children get what setting the DACL by path gives them.
    #[test]
    fn existing_children_inherit_the_same_protection_as_by_path() {
        const SID_USERS: &str = "S-1-5-32-545";
        const INHERITED: u8 = 0x10;

        let base = tempfile::tempdir().unwrap();
        let me = uplink_proto::transport::windows::current_process_user_sid().unwrap();
        // Everything below starts with an inherited entry that must go away.
        let open = SecurityDescriptor::from_sddl(&format!("D:P(A;OICI;FA;;;{me})(A;OICI;FR;;;BU)"))
            .unwrap();
        set_protected_dacl(base.path(), &open).unwrap();
        let children = [
            "file",
            "sub",
            "sub/nested",
            "sub/nested/file",
            "explicit",
            "protected",
            "link",
        ];
        let make = |name: &str| {
            let dir = base.path().join(name).join("dir");
            let target = base.path().join(name).join("target");
            std::fs::create_dir_all(dir.join("sub/nested")).unwrap();
            std::fs::create_dir(&target).unwrap();
            for file in ["file", "sub/nested/file", "explicit", "protected"] {
                std::fs::write(dir.join(file), b"x").unwrap();
            }
            std::fs::write(target.join("file"), b"x").unwrap();
            make_junction(&dir.join("link"), &target);
            let granted = std::process::Command::new("icacls")
                .arg(dir.join("explicit"))
                .args(["/grant", "*S-1-5-11:R"])
                .output()
                .unwrap();
            assert!(granted.status.success(), "{granted:?}");
            let own = SecurityDescriptor::from_sddl(&format!("D:P(A;;FA;;;{me})")).unwrap();
            set_protected_dacl(&dir.join("protected"), &own).unwrap();
            (dir, target)
        };
        let state = |(dir, target): &(PathBuf, PathBuf)| {
            let mut paths = vec![dir.clone(), target.clone(), target.join("file")];
            paths.extend(children.iter().map(|child| dir.join(child)));
            paths
                .iter()
                .map(|path| {
                    let name = path.strip_prefix(base.path()).unwrap().to_path_buf();
                    let name = name.components().skip(1).collect::<PathBuf>();
                    (name, file_security(path).unwrap())
                })
                .collect::<Vec<_>>()
        };
        let descriptor = descriptor_with_test_user();
        let by_path = make("by-path");
        let by_handle = make("by-handle");
        let before = state(&by_handle);

        set_protected_dacl(&by_path.0, &descriptor).unwrap();
        secure_in_place(&by_handle.0, &descriptor, &|_| true).unwrap();
        let secured = state(&by_handle);
        assert_eq!(secured, state(&by_path));
        for ((name, (_, was)), (_, (_, now))) in before.iter().zip(&secured) {
            let users = |dacl: &DaclSummary| {
                dacl.aces
                    .iter()
                    .any(|ace| ace.sid == SID_USERS && ace.flags & INHERITED != 0)
            };
            assert_eq!(users(was), !name.ends_with("protected"), "{name:?}");
            assert_eq!(users(now), name.starts_with("target"), "{name:?}");
        }

        secure_in_place(&by_handle.0, &descriptor, &|_| true).unwrap();
        assert_eq!(state(&by_handle), secured, "a second pass changes nothing");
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
