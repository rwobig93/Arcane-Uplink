//! Account names for the IPC peers that acknowledge alerts.
//!
//! A peer is recorded as a Windows user SID or `uid <n>` on Unix. Resolving it
//! can block on a domain controller, so each distinct peer is looked up once
//! and the outcome (including a failure) is cached for the process lifetime.

use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::Mutex;

/// Resolves peer identifiers to account names, caching every outcome.
#[derive(Default)]
pub struct PeerNames {
    cache: Mutex<HashMap<String, Option<String>>>,
}

impl PeerNames {
    /// The process-wide resolver shared by every persistence handle.
    pub fn global() -> &'static PeerNames {
        static NAMES: OnceLock<PeerNames> = OnceLock::new();
        NAMES.get_or_init(PeerNames::default)
    }

    /// `DOMAIN\user` (Windows) or the user name (Unix) for `actor`; `None`
    /// when it is malformed or the account cannot be found.
    pub fn resolve(&self, actor: &str) -> Option<String> {
        if let Some(hit) = self.cache.lock().get(actor) {
            return hit.clone();
        }
        let name = lookup(actor);
        self.cache.lock().insert(actor.to_owned(), name.clone());
        name
    }

    #[cfg(test)]
    fn cached(&self, actor: &str) -> bool {
        self.cache.lock().contains_key(actor)
    }
}

#[cfg(windows)]
fn lookup(actor: &str) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::{LookupAccountSidW, PSID, SID_NAME_USE};

    let wide: Vec<u16> = actor.encode_utf16().chain(Some(0)).collect();
    let mut sid = PSID::default();
    // SAFETY: `wide` is NUL-terminated; on success `sid` is a LocalAlloc'd
    // buffer that is freed below on every path after this call.
    unsafe { ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut sid) }.ok()?;

    let mut name = vec![0u16; 256];
    let mut domain = vec![0u16; 256];
    let mut name_len = name.len() as u32;
    let mut domain_len = domain.len() as u32;
    let mut kind = SID_NAME_USE::default();
    // SAFETY: both buffers outlive the call and the lengths describe them; `sid`
    // is valid until the `LocalFree` that follows.
    let looked_up = unsafe {
        let result = LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        );
        let _ = LocalFree(Some(HLOCAL(sid.0)));
        result
    };
    looked_up.ok()?;

    let name = String::from_utf16_lossy(&name[..name_len as usize]);
    let domain = String::from_utf16_lossy(&domain[..domain_len as usize]);
    match (domain.is_empty(), name.is_empty()) {
        (_, true) => None,
        (true, false) => Some(name),
        (false, false) => Some(format!("{domain}\\{name}")),
    }
}

#[cfg(unix)]
fn lookup(actor: &str) -> Option<String> {
    let uid: u32 = actor.strip_prefix("uid ")?.trim().parse().ok()?;
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .ok()
        .flatten()
        .map(|user| user.name)
}

#[cfg(not(any(windows, unix)))]
fn lookup(_actor: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_or_unknown_value_resolves_to_nothing() {
        let names = PeerNames::default();
        assert_eq!(names.resolve(""), None);
        assert_eq!(names.resolve("not a peer"), None);
        assert_eq!(names.resolve("uid abc"), None);
    }

    #[test]
    fn a_failed_lookup_is_cached_too() {
        let names = PeerNames::default();
        assert!(!names.cached("garbage"));
        assert_eq!(names.resolve("garbage"), None);
        assert!(names.cached("garbage"));
        assert_eq!(names.resolve("garbage"), None);
    }

    #[cfg(windows)]
    #[test]
    fn the_well_known_system_sid_resolves_to_a_system_account() {
        let names = PeerNames::default();
        let name = names.resolve("S-1-5-18").expect("SYSTEM resolves");
        assert!(name.to_uppercase().contains("SYSTEM"), "{name}");
        assert!(names.cached("S-1-5-18"));
        assert_eq!(names.resolve("S-1-5-18"), Some(name));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_current_uid_resolves_on_linux() {
        let uid = nix::unistd::Uid::current().as_raw();
        let names = PeerNames::default();
        let actor = format!("uid {uid}");
        assert!(names.resolve(&actor).is_some());
        assert!(names.cached(&actor));
    }
}
