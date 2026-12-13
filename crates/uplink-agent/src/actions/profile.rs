//! The profile folder of the account a request came from, so deleting that
//! user's own files needs no acknowledgement while another user's still does.

use super::executor::Account;

impl Account {
    /// Home folder of the account: the registry ProfileList entry for a SID,
    /// the passwd home for a uid. `None` when the account has none.
    pub fn profile_dir(&self) -> Option<String> {
        match self {
            Account::Sid(sid) => uplink_osops::env::HostPathEnv::profile_of_sid(sid),
            Account::Uid(uid) => Self::unix_home(*uid),
        }
    }

    #[cfg(target_os = "linux")]
    fn unix_home(uid: u32) -> Option<String> {
        nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
            .ok()
            .flatten()
            .map(|user| user.dir.to_string_lossy().into_owned())
            .filter(|dir| dir.starts_with('/') && dir != "/")
    }

    #[cfg(not(target_os = "linux"))]
    fn unix_home(_uid: u32) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_sid_resolves_to_its_registry_profile() {
        let profile = Account::Sid("S-1-5-18".into()).profile_dir().unwrap();
        assert!(profile.to_ascii_lowercase().ends_with("systemprofile"));
        assert_eq!(Account::Sid("not a sid".into()).profile_dir(), None);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_uid_has_no_profile_off_linux() {
        assert_eq!(Account::Uid(1000).profile_dir(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn root_resolves_to_its_passwd_home() {
        let home = Account::Uid(0).profile_dir().unwrap();
        assert!(home.starts_with('/'));
    }
}
