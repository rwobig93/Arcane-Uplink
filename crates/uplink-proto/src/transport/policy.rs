//! Pure, platform-independent security policy for the transports: the named
//! pipe DACL and the rules a client uses to decide whether the process at the
//! other end of the endpoint is a trustworthy agent. Kept free of OS calls so
//! it is unit tested on every platform.

use std::ffi::OsStr;
use std::fmt;
use std::io;

use uplink_core::build_identity::BuildIdentity;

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

/// The part of the client-side check on Unix that holds everywhere: the
/// socket's server process must run as root or the packaged service account,
/// or - in dev mode only - the client's own user. [`check_unix_server`] is the
/// complete check.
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

/// Why a client leaves an agent endpoint alone although it could be opened,
/// or cannot find it for a reason the user has to know about. Travels inside
/// an [`io::Error`] without an OS error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EndpointProblem {
    /// The program serving the endpoint is not an agent this client accepts.
    #[error("not a trusted agent identity")]
    Untrusted,
    /// A Flatpak started through a setuid `bwrap` shows the server's real uid
    /// but no account names, so the agent cannot be told from another program.
    #[error("agent account not visible in this Flatpak sandbox")]
    UnsupportedFlatpak,
    /// The sandbox has no agent folder, or one that was deleted since.
    /// Flatpak adds folders only when it starts the app.
    #[error("agent folder not present in this Flatpak sandbox")]
    FlatpakFolderMissing,
}

impl EndpointProblem {
    const ALL: [Self; 3] = [
        Self::Untrusted,
        Self::UnsupportedFlatpak,
        Self::FlatpakFolderMissing,
    ];

    /// The error a transport returns; `context` precedes the problem's text.
    pub fn into_error(self, context: impl fmt::Display) -> io::Error {
        let kind = match self {
            Self::Untrusted | Self::UnsupportedFlatpak => io::ErrorKind::PermissionDenied,
            Self::FlatpakFolderMissing => io::ErrorKind::NotFound,
        };
        io::Error::new(kind, format!("{context}: {self}"))
    }

    /// Recovers the problem from the text of an error made by
    /// [`Self::into_error`], the only form a connection status carries it in.
    pub fn from_error_text(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|problem| text.ends_with(&format!(": {problem}")))
    }
}

/// The folder holding the agent socket, as a sandboxed client sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunFolder {
    pub uid: u32,
    pub gid: u32,
    /// `st_mode`.
    pub mode: u32,
    /// 0 once the folder was deleted on the host.
    pub links: u64,
}

/// What a client in a Flatpak knows about the installed agent's endpoint.
///
/// Inside the sandbox's user namespace the agent's account has no mapping, so
/// the kernel reports it as the overflow uid, and there is no account entry to
/// look up. The one group with a mapping and a name is the primary group of
/// the app's user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlatpakEndpoint {
    /// `None` when the kernel's value could not be read; nothing is accepted
    /// then.
    pub overflow_uid: Option<u32>,
    pub overflow_gid: Option<u32>,
    /// The group [`AGENT_SERVICE_ACCOUNT`]. Known only when it is the primary
    /// group of the app's user, as after `sg` or `newgrp`.
    pub agent_gid: Option<u32>,
    /// `None` when there is no such folder.
    pub folder: Option<RunFolder>,
}

impl FlatpakEndpoint {
    /// The one endpoint the Flatpak rule covers.
    pub const PATH: &str = BuildIdentity::INSTALLED.socket_path;

    /// Folder access the agent's unit never gives: group write, and anything
    /// for others.
    const FOREIGN_ACCESS: u32 = 0o027;

    /// Calls `observe` only for a client that is `in_flatpak` and connects to
    /// exactly [`Self::PATH`]. `None` for everyone else, who keep the rule of
    /// [`unix_server_trusted`] alone.
    pub fn for_client(
        in_flatpak: bool,
        endpoint: &OsStr,
        observe: impl FnOnce() -> Self,
    ) -> Option<Self> {
        (in_flatpak && endpoint == Self::PATH).then(observe)
    }

    /// Whether the sandbox does not hold the folder the agent uses.
    pub fn folder_missing(&self) -> bool {
        self.folder.is_none_or(|folder| folder.links == 0)
    }

    /// Every account of the host shows the same uid, so only its access and
    /// group tell the agent's folder from one of another account. With no
    /// access for others, reaching the socket also proves that the app's user
    /// is in the folder's group.
    fn set_up_for_agent(&self, server_gid: u32) -> bool {
        let can_be_agents = |gid| self.overflow_gid == Some(gid) || self.agent_gid == Some(gid);
        can_be_agents(server_gid)
            && self.folder.is_some_and(|folder| {
                folder.mode & Self::FOREIGN_ACCESS == 0 && can_be_agents(folder.gid)
            })
    }

    /// `/run` belongs to the app inside the sandbox, so a socket there can be
    /// the app user's own. That user is mapped and shows its own uid, on the
    /// socket's server as on the folder. A client whose own uid is the
    /// overflow uid cannot tell itself from anyone else and accepts nobody.
    fn judge(
        &self,
        server_uid: u32,
        server_gid: u32,
        service_account_uid: Option<u32>,
        current_uid: u32,
    ) -> Result<(), EndpointProblem> {
        let from_host =
            server_uid != current_uid && self.folder.is_some_and(|folder| folder.uid == server_uid);
        match self.overflow_uid {
            Some(overflow) if from_host && server_uid == overflow => self
                .set_up_for_agent(server_gid)
                .then_some(())
                .ok_or(EndpointProblem::Untrusted),
            Some(_) if from_host && service_account_uid.is_none() => {
                Err(EndpointProblem::UnsupportedFlatpak)
            }
            _ => Err(EndpointProblem::Untrusted),
        }
    }
}

/// The complete client-side check on Unix: [`unix_server_trusted`], and for a
/// client in a Flatpak the rule of [`FlatpakEndpoint`] after it.
pub fn check_unix_server(
    server_uid: u32,
    server_gid: u32,
    service_account_uid: Option<u32>,
    current_uid: u32,
    trust: ServerTrust,
    flatpak: Option<FlatpakEndpoint>,
) -> Result<(), EndpointProblem> {
    if unix_server_trusted(server_uid, service_account_uid, current_uid, trust) {
        return Ok(());
    }
    flatpak.map_or(Err(EndpointProblem::Untrusted), |endpoint| {
        endpoint.judge(server_uid, server_gid, service_account_uid, current_uid)
    })
}

/// The id the kernel shows for users or groups without a mapping, from the
/// text of `/proc/sys/kernel/overflowuid` or `overflowgid`.
pub fn parse_overflow_id(text: &str) -> Option<u32> {
    text.trim().parse().ok()
}

/// A peer's pid as this process can use it. The kernel reports 0 for a
/// process in a pid namespace this one cannot see, as between a Flatpak
/// sandbox and the host.
pub fn visible_pid(pid: Option<i32>) -> Option<u32> {
    pid.and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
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

    const APP_UID: u32 = 1000;
    const AGENT_UID: u32 = 995;
    const OVERFLOW_UID: u32 = 65534;
    const APP_GID: u32 = 100;
    const AGENT_GID: u32 = 994;
    const OVERFLOW_GID: u32 = 65533;

    /// The agent's folder in every respect but the given ones.
    fn endpoint(overflow_uid: Option<u32>, folder_uid: u32) -> Option<FlatpakEndpoint> {
        Some(FlatpakEndpoint {
            overflow_uid,
            overflow_gid: Some(OVERFLOW_GID),
            agent_gid: None,
            folder: Some(RunFolder {
                uid: folder_uid,
                gid: OVERFLOW_GID,
                mode: 0o750,
                links: 2,
            }),
        })
    }

    /// The check of a shipped app, which has no account entry for the agent.
    fn check(server_uid: u32, flatpak: Option<FlatpakEndpoint>) -> Result<(), EndpointProblem> {
        check_unix_server(
            server_uid,
            OVERFLOW_GID,
            None,
            APP_UID,
            ServerTrust::Privileged,
            flatpak,
        )
    }

    /// The check of a server that shows the overflow uid, as does the folder.
    fn check_unmapped(
        server_gid: u32,
        agent_gid: Option<u32>,
        folder_gid: u32,
        folder_mode: u32,
    ) -> Result<(), EndpointProblem> {
        let flatpak = FlatpakEndpoint {
            overflow_uid: Some(OVERFLOW_UID),
            overflow_gid: Some(OVERFLOW_GID),
            agent_gid,
            folder: Some(RunFolder {
                uid: OVERFLOW_UID,
                gid: folder_gid,
                mode: folder_mode,
                links: 2,
            }),
        };
        check_unix_server(
            OVERFLOW_UID,
            server_gid,
            None,
            APP_UID,
            ServerTrust::Privileged,
            Some(flatpak),
        )
    }

    /// The modes the unit and its tmpfiles.d fallback give the folder.
    fn shipped_folder_modes() -> [u32; 2] {
        let unit = include_str!("../../../uplink-agent/dist/linux/arcane-uplink-agent.service");
        let tmpfiles =
            include_str!("../../../../packaging/linux/agent/tmpfiles.d/arcane-uplink.conf");
        let unit = unit
            .lines()
            .find_map(|line| line.strip_prefix("RuntimeDirectoryMode="));
        let tmpfiles = tmpfiles
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|fields| fields.get(1) == Some(&"/run/arcane-uplink"))
            .map(|fields| fields[2]);
        [unit, tmpfiles].map(|mode| u32::from_str_radix(mode.unwrap(), 8).unwrap())
    }

    #[test]
    fn a_flatpak_accepts_the_folder_as_the_packages_make_it() {
        for mode in shipped_folder_modes() {
            // `st_mode` also holds the file type.
            let mode = 0o040_000 | mode;
            assert_eq!(
                check_unmapped(OVERFLOW_GID, None, OVERFLOW_GID, mode),
                Ok(())
            );
            // `arcane-uplink` is the primary group of the app's user.
            assert_eq!(
                check_unmapped(AGENT_GID, Some(AGENT_GID), AGENT_GID, mode),
                Ok(())
            );
            // The same, for an agent that root started by hand.
            assert_eq!(
                check_unmapped(OVERFLOW_GID, Some(AGENT_GID), AGENT_GID, mode),
                Ok(())
            );
        }
    }

    /// Another user's server in a 0755 folder. Whether that user or root owns
    /// the folder makes no difference in the sandbox: both show the overflow
    /// uid.
    #[test]
    fn another_users_server_in_a_folder_open_to_others_is_refused() {
        assert_eq!(
            check_unmapped(OVERFLOW_GID, None, OVERFLOW_GID, 0o755),
            Err(EndpointProblem::Untrusted)
        );
    }

    #[test]
    fn a_folder_with_access_the_agent_never_gives_is_refused() {
        for mode in [0o770, 0o720, 0o754, 0o752, 0o751, 0o777, 0o1777] {
            assert_eq!(
                check_unmapped(OVERFLOW_GID, None, OVERFLOW_GID, mode),
                Err(EndpointProblem::Untrusted),
                "{mode:o}"
            );
        }
        // An administrator may take access away.
        assert_eq!(
            check_unmapped(OVERFLOW_GID, None, OVERFLOW_GID, 0o710),
            Ok(())
        );
    }

    /// Accounts often share one primary group, such as `users`.
    #[test]
    fn the_primary_group_of_the_apps_user_is_not_the_agents() {
        for (server_gid, folder_gid) in [
            (APP_GID, OVERFLOW_GID),
            (OVERFLOW_GID, APP_GID),
            (APP_GID, APP_GID),
        ] {
            assert_eq!(
                check_unmapped(server_gid, None, folder_gid, 0o750),
                Err(EndpointProblem::Untrusted)
            );
        }
    }

    #[test]
    fn a_flatpak_accepts_the_unmapped_agent_on_the_fixed_endpoint() {
        let flatpak = endpoint(Some(OVERFLOW_UID), OVERFLOW_UID);
        assert_eq!(check(OVERFLOW_UID, flatpak), Ok(()));
        // The kernel's value counts, not the usual one.
        assert_eq!(check(60000, endpoint(Some(60000), 60000)), Ok(()));
        assert_eq!(
            check(OVERFLOW_UID, endpoint(Some(60000), 60000)),
            Err(EndpointProblem::Untrusted)
        );
    }

    #[test]
    fn the_overflow_uid_is_refused_outside_the_flatpak_rule() {
        for trust in [
            ServerTrust::Privileged,
            ServerTrust::PrivilegedOrCurrentUser,
        ] {
            for account in [None, Some(AGENT_UID)] {
                assert_eq!(
                    check_unix_server(OVERFLOW_UID, OVERFLOW_GID, account, APP_UID, trust, None),
                    Err(EndpointProblem::Untrusted)
                );
            }
        }
    }

    #[test]
    fn the_flatpak_rule_covers_only_the_fixed_endpoint_in_a_flatpak() {
        let seen = endpoint(Some(OVERFLOW_UID), OVERFLOW_UID).unwrap();
        let covered = |in_flatpak, path: &str| {
            FlatpakEndpoint::for_client(in_flatpak, OsStr::new(path), || seen).is_some()
        };
        assert_eq!(FlatpakEndpoint::PATH, "/run/arcane-uplink/agent.sock");
        assert!(covered(true, "/run/arcane-uplink/agent.sock"));
        for other in [
            "/run/arcane-uplink-dev/agent.sock",
            "/run/arcane-uplink/other.sock",
            "/run/arcane-uplink/../arcane-uplink/agent.sock",
            "/run//arcane-uplink/agent.sock",
            "run/arcane-uplink/agent.sock",
            "/run/user/1000/agent.sock",
            "/tmp/agent.sock",
            "",
        ] {
            assert!(!covered(true, other), "{other}");
        }
        let unread = || panic!("a client outside Flatpak looked at the sandbox");
        let path = OsStr::new(FlatpakEndpoint::PATH);
        assert_eq!(FlatpakEndpoint::for_client(false, path, unread), None);
    }

    #[test]
    fn a_socket_of_the_apps_own_user_is_refused_in_a_flatpak() {
        for folder_uid in [APP_UID, OVERFLOW_UID] {
            assert_eq!(
                check(APP_UID, endpoint(Some(OVERFLOW_UID), folder_uid)),
                Err(EndpointProblem::Untrusted)
            );
        }
    }

    #[test]
    fn a_folder_the_app_user_made_is_refused_whoever_serves_it() {
        for server_uid in [OVERFLOW_UID, AGENT_UID] {
            assert_eq!(
                check(server_uid, endpoint(Some(OVERFLOW_UID), APP_UID)),
                Err(EndpointProblem::Untrusted)
            );
        }
        let no_folder = endpoint(Some(OVERFLOW_UID), OVERFLOW_UID).map(|seen| FlatpakEndpoint {
            folder: None,
            ..seen
        });
        assert_eq!(
            check(OVERFLOW_UID, no_folder),
            Err(EndpointProblem::Untrusted)
        );
    }

    #[test]
    fn a_client_without_a_uid_of_its_own_accepts_nobody() {
        assert_eq!(
            check_unix_server(
                OVERFLOW_UID,
                OVERFLOW_GID,
                None,
                OVERFLOW_UID,
                ServerTrust::Privileged,
                endpoint(Some(OVERFLOW_UID), OVERFLOW_UID),
            ),
            Err(EndpointProblem::Untrusted)
        );
    }

    #[test]
    fn an_unreadable_overflow_uid_accepts_nobody() {
        for server_uid in [OVERFLOW_UID, AGENT_UID] {
            assert_eq!(
                check(server_uid, endpoint(None, server_uid)),
                Err(EndpointProblem::Untrusted)
            );
        }
    }

    #[test]
    fn a_real_uid_without_an_account_name_is_an_unsupported_flatpak() {
        let flatpak = endpoint(Some(OVERFLOW_UID), AGENT_UID);
        assert_eq!(
            check(AGENT_UID, flatpak),
            Err(EndpointProblem::UnsupportedFlatpak)
        );
        // With an account entry the uid is known to be the wrong one.
        assert_eq!(
            check_unix_server(
                AGENT_UID,
                AGENT_GID,
                Some(990),
                APP_UID,
                ServerTrust::Privileged,
                flatpak
            ),
            Err(EndpointProblem::Untrusted)
        );
        // `nobody` on such a host has the overflow uid for real.
        assert_eq!(
            check(OVERFLOW_UID, flatpak),
            Err(EndpointProblem::Untrusted)
        );
    }

    #[test]
    fn the_rule_for_everyone_holds_in_a_flatpak_too() {
        let flatpak = endpoint(Some(OVERFLOW_UID), APP_UID);
        assert_eq!(check(0, flatpak), Ok(()));
        assert_eq!(
            check_unix_server(
                AGENT_UID,
                AGENT_GID,
                Some(AGENT_UID),
                APP_UID,
                ServerTrust::Privileged,
                flatpak
            ),
            Ok(())
        );
    }

    /// Without the Flatpak rule the outcome is the plain one for every
    /// combination of identities.
    #[test]
    fn a_client_outside_flatpak_keeps_the_plain_rule() {
        let uids = [0, AGENT_UID, APP_UID, 1001, OVERFLOW_UID, u32::MAX];
        for server in uids {
            for client in uids {
                for account in [None, Some(AGENT_UID), Some(OVERFLOW_UID)] {
                    for trust in [
                        ServerTrust::Privileged,
                        ServerTrust::PrivilegedOrCurrentUser,
                    ] {
                        let plain = unix_server_trusted(server, account, client, trust);
                        assert_eq!(
                            check_unix_server(server, OVERFLOW_GID, account, client, trust, None),
                            plain.then_some(()).ok_or(EndpointProblem::Untrusted),
                            "{server} {client} {account:?} {trust:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_missing_or_deleted_folder_is_recognised() {
        let seen = endpoint(Some(OVERFLOW_UID), OVERFLOW_UID).unwrap();
        let missing = |folder| FlatpakEndpoint { folder, ..seen }.folder_missing();
        let folder = |links| seen.folder.map(|folder| RunFolder { links, ..folder });
        assert!(missing(None));
        assert!(missing(folder(0)));
        assert!(!missing(folder(2)));
    }

    #[test]
    fn a_problem_survives_as_error_text() {
        for problem in EndpointProblem::ALL {
            let error = problem.into_error("refusing agent socket served by uid 7");
            assert_eq!(error.raw_os_error(), None);
            let text = crate::client::ClientError::from(error).to_string();
            assert_eq!(EndpointProblem::from_error_text(&text), Some(problem));
        }
        for other in [
            "transport error: No such file or directory (os error 2)",
            "transport error: Permission denied (os error 13)",
            "connection closed",
            "",
        ] {
            assert_eq!(EndpointProblem::from_error_text(other), None, "{other}");
        }
    }

    #[test]
    fn an_overflow_id_is_parsed_from_the_kernels_text() {
        assert_eq!(parse_overflow_id("65534\n"), Some(65534));
        assert_eq!(parse_overflow_id("60000"), Some(60000));
        for bad in ["", "\n", "-1", "nobody", "65534 1"] {
            assert_eq!(parse_overflow_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_pid_from_another_namespace_is_no_pid() {
        assert_eq!(visible_pid(Some(42)), Some(42));
        for hidden in [None, Some(0), Some(-1)] {
            assert_eq!(visible_pid(hidden), None);
        }
    }
}
