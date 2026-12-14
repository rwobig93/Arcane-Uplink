//! Linux implementations of the authorisation lookups: polkit over the
//! system D-Bus (`zbus`, calling `org.freedesktop.PolicyKit1.Authority.
//! CheckAuthorization` directly - the `polkit` crate family wraps the C
//! libpolkit and would add a GObject/glib build dependency) and NSS
//! supplementary group membership (`getgrouplist`).

use std::collections::HashMap;
use std::ffi::CString;
use std::time::Duration;

use async_trait::async_trait;
use nix::unistd::{getgrouplist, Gid, Uid, User};
use tokio::sync::OnceCell;
use uplink_proto::transport::UnixPeer;
use zbus::Variant;

use crate::authz::{GroupMembership, PolkitAuthority};

/// `CheckAuthorizationFlags::AllowUserInteraction`: lets the user's polkit
/// agent prompt (e.g. for `auth_admin_keep`).
const ALLOW_USER_INTERACTION: u32 = 1;

pub struct ZbusPolkitAuthority {
    connection: OnceCell<zbus::Connection>,
    timeout: Duration,
}

impl Default for ZbusPolkitAuthority {
    fn default() -> Self {
        Self {
            connection: OnceCell::new(),
            timeout: Duration::from_secs(120),
        }
    }
}

#[async_trait]
impl PolkitAuthority for ZbusPolkitAuthority {
    async fn check_authorization(
        &self,
        action_id: &str,
        subject: &UnixPeer,
    ) -> Result<bool, String> {
        let (Some(pid), Some(start_time)) = (subject.pid, subject.process_start_time) else {
            return Err("subject pid/start-time unavailable".into());
        };
        let uid = i32::try_from(subject.uid).map_err(|_| "uid out of range".to_string())?;
        let connection = self
            .connection
            .get_or_try_init(zbus::Connection::system)
            .await
            .map_err(|err| format!("system bus unavailable: {err}"))?;

        // Subject `(sa{sv})` of kind unix-process. start-time pins the check
        // to the exact process that connected, defeating PID re-use.
        let mut subject_details: HashMap<&str, Variant<'_>> = HashMap::new();
        subject_details.insert("pid", Variant::from(pid));
        subject_details.insert("start-time", Variant::from(start_time));
        subject_details.insert("uid", Variant::from(uid));
        let details: HashMap<&str, &str> = HashMap::new();
        let body = (
            ("unix-process", subject_details),
            action_id,
            details,
            ALLOW_USER_INTERACTION,
            "",
        );

        let call = connection.call_method(
            Some("org.freedesktop.PolicyKit1"),
            "/org/freedesktop/PolicyKit1/Authority",
            Some("org.freedesktop.PolicyKit1.Authority"),
            "CheckAuthorization",
            &body,
        );
        let reply = tokio::time::timeout(self.timeout, call)
            .await
            .map_err(|_| "polkit check timed out".to_string())?
            .map_err(|err| format!("CheckAuthorization failed: {err}"))?;
        let (is_authorized, _is_challenge, _details): (bool, bool, HashMap<String, String>) = reply
            .body()
            .deserialize()
            .map_err(|err| format!("unexpected CheckAuthorization reply: {err}"))?;
        Ok(is_authorized)
    }
}

/// Group membership via NSS (`/etc/group`, LDAP, ...).
#[derive(Debug, Clone, Copy, Default)]
pub struct NssGroupMembership;

impl GroupMembership for NssGroupMembership {
    fn is_member(&self, uid: u32, primary_gid: u32, group_gid: u32) -> bool {
        if primary_gid == group_gid {
            return true;
        }
        let Ok(Some(user)) = User::from_uid(Uid::from_raw(uid)) else {
            return false;
        };
        let Ok(name) = CString::new(user.name) else {
            return false;
        };
        getgrouplist(&name, Gid::from_raw(primary_gid))
            .map(|groups| groups.iter().any(|g| g.as_raw() == group_gid))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_member_of_its_primary_group_only_when_listed() {
        assert!(NssGroupMembership.is_member(0, 0, 0));
        assert!(!NssGroupMembership.is_member(0, 0, 4_000_000_000));
    }

    #[tokio::test]
    async fn an_unregistered_action_is_never_allowed() {
        // Proves only that the check fails closed: without a system bus the
        // call errors, and with one polkit refuses an unregistered action.
        // Either way it says nothing about whether a registered action can
        // be granted; that needs a live polkitd with the shipped policy.
        let authority = ZbusPolkitAuthority {
            connection: OnceCell::new(),
            timeout: Duration::from_secs(5),
        };
        let peer = UnixPeer {
            pid: Some(std::process::id()),
            uid: nix::unistd::geteuid().as_raw(),
            gid: nix::unistd::getegid().as_raw(),
            process_start_time: Some(1),
        };
        let result = authority
            .check_authorization("dev.arcaneuplink.test-unregistered", &peer)
            .await;
        assert_ne!(result, Ok(true));
    }
}
