//! Pure, platform-independent security policy for the transports: the named
//! pipe DACL and the rules a client uses to decide whether the process at the
//! other end of the endpoint is a trustworthy agent. Kept free of OS calls so
//! it is unit tested on every platform.

use std::io;

use super::ServerTrust;

/// `NT AUTHORITY\SYSTEM`.
pub const SID_LOCAL_SYSTEM: &str = "S-1-5-18";
/// `BUILTIN\Administrators`.
pub const SID_BUILTIN_ADMINISTRATORS: &str = "S-1-5-32-544";
/// `NT AUTHORITY\INTERACTIVE`.
pub const SID_INTERACTIVE: &str = "S-1-5-4";

/// `FILE_ALL_ACCESS` (0x001F01FF).
pub const PIPE_FULL_ACCESS: u32 = 0x001F_01FF;

/// Access granted to Interactive Users: `FILE_GENERIC_READ` (0x00120089) |
/// `FILE_WRITE_DATA` (0x2).
///
/// This is "read/write" for a pipe client **without** `FILE_APPEND_DATA`
/// (0x4), which on a named pipe is `FILE_CREATE_PIPE_INSTANCE`. Granting
/// `GENERIC_WRITE` would let any interactive user create extra server
/// instances of the agent's pipe and impersonate the agent to other clients.
pub const PIPE_CLIENT_ACCESS: u32 = 0x0012_008B;

/// `FILE_CREATE_PIPE_INSTANCE` (== `FILE_APPEND_DATA`).
pub const FILE_CREATE_PIPE_INSTANCE: u32 = 0x0000_0004;

/// Linux account the packaged agent runs as, and the group owning the socket.
pub const AGENT_SERVICE_ACCOUNT: &str = "arcane-uplink";

/// SDDL for the agent's named pipe:
///
/// - `D:P` - protected DACL (no inherited ACEs);
/// - SYSTEM and Administrators: full control;
/// - Interactive Users: [`PIPE_CLIENT_ACCESS`];
/// - the agent process's own user: full control, only when that user is not
///   SYSTEM (console/dev mode), because creating each additional pipe
///   instance requires `FILE_CREATE_PIPE_INSTANCE` on the existing pipe.
///
/// Everyone else (network logons, services, anonymous) has no ACE and is
/// denied. Remote clients are additionally refused via
/// `PIPE_REJECT_REMOTE_CLIENTS`.
pub fn pipe_sddl(process_user_sid: Option<&str>) -> io::Result<String> {
    let mut sddl = format!(
        "D:P(A;;0x{PIPE_FULL_ACCESS:08x};;;SY)(A;;0x{PIPE_FULL_ACCESS:08x};;;BA)(A;;0x{PIPE_CLIENT_ACCESS:08x};;;IU)"
    );
    if let Some(sid) = process_user_sid {
        if !is_well_formed_sid(sid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to embed malformed SID '{sid}' in pipe SDDL"),
            ));
        }
        if sid != SID_LOCAL_SYSTEM {
            sddl.push_str(&format!("(A;;0x{PIPE_FULL_ACCESS:08x};;;{sid})"));
        }
    }
    Ok(sddl)
}

/// `S-1-` followed by digits and dashes only (prevents SDDL injection).
pub fn is_well_formed_sid(sid: &str) -> bool {
    sid.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit() || c == '-')
            && !rest.starts_with('-')
            && !rest.ends_with('-')
            && !rest.contains("--")
    })
}

/// Client-side anti-squatting check on Windows: the pipe's owner must be
/// SYSTEM or Administrators (only privileged principals can own objects as
/// those SIDs), or - in dev mode only - the client's own user.
pub fn windows_server_owner_trusted(
    owner_sid: &str,
    current_user_sid: Option<&str>,
    trust: ServerTrust,
) -> bool {
    if owner_sid == SID_LOCAL_SYSTEM || owner_sid == SID_BUILTIN_ADMINISTRATORS {
        return true;
    }
    matches!(trust, ServerTrust::PrivilegedOrCurrentUser) && current_user_sid == Some(owner_sid)
}

/// Client-side check on Unix: the socket's server process must run as root or
/// the packaged service account, or - in dev mode only - the client's own
/// user.
pub fn unix_server_trusted(
    server_uid: u32,
    service_account_uid: Option<u32>,
    current_uid: u32,
    trust: ServerTrust,
) -> bool {
    if server_uid == 0 || service_account_uid == Some(server_uid) {
        return true;
    }
    matches!(trust, ServerTrust::PrivilegedOrCurrentUser) && server_uid == current_uid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_sddl_grants_exactly_the_documented_principals() {
        let service = pipe_sddl(Some(SID_LOCAL_SYSTEM)).unwrap();
        assert_eq!(
            service,
            "D:P(A;;0x001f01ff;;;SY)(A;;0x001f01ff;;;BA)(A;;0x0012008b;;;IU)"
        );
        let dev = pipe_sddl(Some("S-1-5-21-1-2-3-1001")).unwrap();
        assert!(dev.ends_with("(A;;0x001f01ff;;;S-1-5-21-1-2-3-1001)"));
        assert!(!dev.contains("WD"), "Everyone must never be granted access");
        assert!(
            !dev.contains("AN"),
            "Anonymous must never be granted access"
        );
    }

    #[test]
    fn interactive_users_cannot_create_pipe_instances() {
        assert_eq!(PIPE_CLIENT_ACCESS & FILE_CREATE_PIPE_INSTANCE, 0);
        assert_ne!(PIPE_CLIENT_ACCESS & 0x1, 0, "FILE_READ_DATA");
        assert_ne!(PIPE_CLIENT_ACCESS & 0x2, 0, "FILE_WRITE_DATA");
    }

    #[test]
    fn malformed_sids_are_rejected() {
        for bad in ["", "S-1-", "S-1-5)(A;;GA;;;WD", "WD", "S-1--5", "S-1-5-"] {
            assert!(pipe_sddl(Some(bad)).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn windows_owner_trust_rules() {
        let me = "S-1-5-21-9-9-9-1001";
        let other = "S-1-5-21-9-9-9-1002";
        for trust in [
            ServerTrust::Privileged,
            ServerTrust::PrivilegedOrCurrentUser,
        ] {
            assert!(windows_server_owner_trusted(
                SID_LOCAL_SYSTEM,
                Some(me),
                trust
            ));
            assert!(windows_server_owner_trusted(
                SID_BUILTIN_ADMINISTRATORS,
                None,
                trust
            ));
            assert!(!windows_server_owner_trusted(other, Some(me), trust));
        }
        assert!(!windows_server_owner_trusted(
            me,
            Some(me),
            ServerTrust::Privileged
        ));
        assert!(windows_server_owner_trusted(
            me,
            Some(me),
            ServerTrust::PrivilegedOrCurrentUser
        ));
    }

    #[test]
    fn unix_server_trust_rules() {
        assert!(unix_server_trusted(0, None, 1000, ServerTrust::Privileged));
        assert!(unix_server_trusted(
            990,
            Some(990),
            1000,
            ServerTrust::Privileged
        ));
        assert!(!unix_server_trusted(
            1001,
            Some(990),
            1000,
            ServerTrust::Privileged
        ));
        assert!(!unix_server_trusted(
            1000,
            None,
            1000,
            ServerTrust::Privileged
        ));
        assert!(unix_server_trusted(
            1000,
            None,
            1000,
            ServerTrust::PrivilegedOrCurrentUser
        ));
        assert!(!unix_server_trusted(
            1001,
            None,
            1000,
            ServerTrust::PrivilegedOrCurrentUser
        ));
    }
}
