//! Which paths are safe to register for removal at restart. The Session
//! Manager resolves the stored text as SYSTEM at the next boot, so anyone who
//! can change a folder on the way could point it at another file.

use std::collections::HashMap;
use std::ffi::c_void;

use uplink_core::entity_policy::{NormalPath, OsFlavor};
use windows::core::BOOL;
use windows::Win32::Security::{
    GetAce, GetKernelObjectSecurity, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, IsWellKnownSid,
    WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid, WinLocalSystemSid,
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_TRAVERSE, READ_CONTROL};

use crate::win::{self, OpenSpec, OwnedHandle, ATTR_REPARSE_POINT};

const ACE_ALLOWED: u8 = 0;
const ACE_DENIED: u8 = 1;
/// The entry applies to children only, not to the folder that carries it.
const ACE_INHERIT_ONLY: u8 = 0x08;

const ADD_SUBFOLDER: u32 = 0x0000_0004;
/// Add a file, add a subfolder, delete a child, write attributes (enough to
/// turn an empty folder into a junction), delete, change the permissions or
/// the owner, and the generic write and all bits.
const REDIRECT_RIGHTS: u32 = 0x0000_0002
    | ADD_SUBFOLDER
    | 0x0000_0040
    | 0x0000_0100
    | 0x0001_0000
    | 0x0004_0000
    | 0x0008_0000
    | 0x4000_0000
    | 0x1000_0000;

struct Ace {
    kind: u8,
    flags: u8,
    mask: u32,
    administrative: bool,
}

/// Whether someone other than an administrator can replace or redirect what a
/// folder holds. Unrecognised entry types count as writable, and so does a
/// non-administrator owner, who may grant itself any right.
fn redirectable(owner_administrative: bool, aces: &[Ace], volume_root: bool) -> bool {
    // Every user may create new folders at the root of the system drive, which
    // cannot replace an existing one, and a volume root cannot become a link.
    let rights = if volume_root {
        REDIRECT_RIGHTS & !ADD_SUBFOLDER
    } else {
        REDIRECT_RIGHTS
    };
    !owner_administrative
        || aces.iter().any(|ace| {
            ace.flags & ACE_INHERIT_ONLY == 0
                && match ace.kind {
                    ACE_DENIED => false,
                    ACE_ALLOWED => !ace.administrative && ace.mask & rights != 0,
                    _ => true,
                }
        })
}

/// Remembers the answer per folder, because a plan holds many siblings.
#[derive(Default)]
pub(super) struct RestartGuard {
    folders: HashMap<String, bool>,
}

impl RestartGuard {
    /// Whether only administrators can change any folder above `path`. A
    /// folder that cannot be inspected counts as unsafe.
    pub(super) fn allows(&mut self, path: &str) -> bool {
        let Some((folder, _)) = path.rsplit_once('\\') else {
            return false;
        };
        if let Some(&known) = self.folders.get(folder) {
            return known;
        }
        let safe = chain_is_protected(folder).unwrap_or(false);
        self.folders.insert(folder.to_string(), safe);
        safe
    }
}

/// Checks `folder` and every folder above it, opening each one relative to the
/// last without following links.
fn chain_is_protected(folder: &str) -> Option<bool> {
    // The separator turns a bare `C:` into the drive root.
    let normal = NormalPath::parse(&format!("{folder}\\"), OsFlavor::Windows).ok()?;
    let spec = |directory| OpenSpec {
        access: READ_CONTROL | FILE_TRAVERSE | FILE_READ_ATTRIBUTES,
        directory,
    };
    let mut handle = win::nt_open(None, &win::nt_drive_root(normal.drive()?), spec(true)).ok()?;
    if folder_is_redirectable(&handle, true)? {
        return Some(false);
    }
    for segment in normal.segments() {
        let name: Vec<u16> = segment.encode_utf16().collect();
        handle = win::nt_open(Some(handle.raw()), &name, spec(false)).ok()?;
        let (attributes, tag) = win::attribute_tag(&handle).ok()?;
        if attributes & ATTR_REPARSE_POINT != 0 && win::is_name_surrogate(tag) {
            return Some(false);
        }
        if folder_is_redirectable(&handle, false)? {
            return Some(false);
        }
    }
    Some(true)
}

/// Reads the owner and permissions from the open handle.
fn folder_is_redirectable(handle: &OwnedHandle, volume_root: bool) -> Option<bool> {
    let wanted = (OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION).0;
    let mut needed = 0u32;
    // SAFETY: a null buffer asks for the required length.
    let _ = unsafe { GetKernelObjectSecurity(handle.raw(), wanted, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }
    // `u64` elements keep the descriptor aligned.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    let descriptor = PSECURITY_DESCRIPTOR(buffer.as_mut_ptr().cast::<c_void>());
    // SAFETY: the buffer holds at least `needed` writable bytes.
    unsafe { GetKernelObjectSecurity(handle.raw(), wanted, Some(descriptor), needed, &mut needed) }
        .ok()?;

    let mut defaulted = BOOL(0);
    let mut owner = PSID::default();
    // SAFETY: the descriptor was filled above and outlives `owner`.
    unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) }.ok()?;
    let mut present = BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: the descriptor was filled above and outlives `dacl`.
    unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) }
        .ok()?;
    // No permission list grants everyone full access.
    if owner.is_invalid() || !present.as_bool() || dacl.is_null() {
        return None;
    }

    let mut aces = Vec::new();
    // SAFETY: `dacl` points into the live descriptor.
    for index in 0..u32::from(unsafe { (*dacl).AceCount }) {
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: the index is within the list's entry count.
        unsafe { GetAce(dacl, index, &mut raw) }.ok()?;
        // SAFETY: every entry starts with a header.
        let header = unsafe { &*raw.cast::<ACE_HEADER>() };
        let (mask, administrative) = if header.AceType == ACE_ALLOWED {
            // SAFETY: an allow entry has this layout, with the SID inline.
            let ace = unsafe { &*raw.cast::<ACCESS_ALLOWED_ACE>() };
            let sid = PSID(std::ptr::addr_of!(ace.SidStart).cast_mut().cast());
            (ace.Mask, is_administrative(sid))
        } else {
            (0, false)
        };
        aces.push(Ace {
            kind: header.AceType,
            flags: header.AceFlags,
            mask,
            administrative,
        });
    }
    Some(redirectable(is_administrative(owner), &aces, volume_root))
}

/// SYSTEM, Administrators, the creator or owner placeholders (the owner is
/// checked on its own) and service accounts such as TrustedInstaller.
fn is_administrative(sid: PSID) -> bool {
    let well_known = [
        WinLocalSystemSid,
        WinBuiltinAdministratorsSid,
        WinCreatorOwnerSid,
        WinCreatorOwnerRightsSid,
    ];
    // SAFETY: `sid` points to a valid SID inside a live descriptor.
    if well_known
        .iter()
        .any(|&kind| unsafe { IsWellKnownSid(sid, kind) }.as_bool())
    {
        return true;
    }
    // Service SIDs are `S-1-5-80-*`.
    // SAFETY: as above; the sub-authority is read only when there is one.
    unsafe {
        (*GetSidIdentifierAuthority(sid)).Value == [0, 0, 0, 0, 0, 5]
            && *GetSidSubAuthorityCount(sid) > 0
            && *GetSidSubAuthority(sid, 0) == 80
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(mask: u32, flags: u8, administrative: bool) -> Ace {
        Ace {
            kind: ACE_ALLOWED,
            flags,
            mask,
            administrative,
        }
    }

    #[test]
    fn only_rights_that_can_redirect_a_folder_count() {
        let admins = allow(0x001f_01ff, 0, true);
        let users_read = allow(0x0012_00a9, 0, false);
        assert!(!redirectable(true, &[admins, users_read], false));
        assert!(redirectable(false, &[], false));
        for mask in [
            0x2,
            0x4,
            0x40,
            0x100,
            0x1_0000,
            0x4_0000,
            0x8_0000,
            0x4000_0000,
        ] {
            assert!(
                redirectable(true, &[allow(mask, 0, false)], false),
                "{mask:#x}"
            );
        }
        assert!(!redirectable(
            true,
            &[allow(0x0013_01bf, ACE_INHERIT_ONLY, false)],
            false
        ));
        let unknown = Ace {
            kind: 9,
            flags: 0,
            mask: 0,
            administrative: false,
        };
        assert!(redirectable(true, &[unknown], false));
    }

    #[test]
    fn a_volume_root_may_allow_new_folders_only() {
        assert!(!redirectable(true, &[allow(ADD_SUBFOLDER, 0, false)], true));
        assert!(redirectable(true, &[allow(0x0013_01bf, 0, false)], true));
    }

    /// Reads permissions only; nothing is registered for removal.
    #[test]
    fn system_folders_pass_and_folders_users_can_write_do_not() {
        let system_root = std::env::var("SystemRoot").unwrap();
        let mut guard = RestartGuard::default();
        assert!(guard.allows(&format!(r"{system_root}\System32\drivers\etc\hosts")));
        // Not the temp folder: only administrators can write to that of the system account.
        let public = std::env::var("PUBLIC").unwrap();
        assert!(!guard.allows(&format!(r"{public}\uplink-restart-guard.txt")));
        assert!(!guard.allows(&format!(r"{system_root}\no-such-folder\x")));
    }
}
