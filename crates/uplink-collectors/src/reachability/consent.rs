//! Consent gate for `Configure`-tier commands (security review findings F3
//! and F4).
//!
//! Windows admits any *interactive* token to `Configure`, while Linux gates
//! the same tier behind polkit (see below). On top of the tier check, every
//! `Configure` command carries a [`ConsentClass`] that decides which Windows
//! tokens may run it:
//!
//! - [`ConsentClass::LocalSetting`] - agent-local state only; any caller the
//!   tier check admitted.
//! - [`ConsentClass::Egress`] - makes the agent probe or send to a
//!   caller-chosen destination (reachability targets, remote alert channels).
//!   Product decision (user, 2026-09-28, "narrow" scope): the
//!   agent acts on behalf of the signed-in user, so an *interactive* token is
//!   enough - no elevation. Non-interactive tokens (services, network and
//!   batch logons) and unidentified callers are still refused. What bounds
//!   the reach is the pillars' own guards (`ProbeLimits`, the `net_guard` SSRF
//!   policy), not this gate.
//! - [`ConsentClass::Privileged`] - a standing machine-wide change to the
//!   LocalSystem agent (opening the local REST API, minting its token,
//!   enabling unattended installs). Needs an elevated administrator or SYSTEM
//!   token, matching Linux's `auth_admin`. **The default for anything
//!   unclassified**, so a new command fails closed at the strictest class.
//!
//! Linux applies the same classes through polkit, in the agent dispatcher:
//! `LocalSetting` and `Egress` need `dev.arcaneuplink.configure-egress`
//! (`allow_active=yes`), `Privileged` keeps `dev.arcaneuplink.configure`
//! (`auth_admin`). This gate then allows a Unix peer.
//!
//! # Why the rule lives in this crate
//!
//! The reachability pillar's configure boundary is
//! [`ReachabilityBackend::handle`](crate::reachability::service::ReachabilityBackend),
//! which is here, and `uplink-agent` depends on `uplink-collectors`, not the
//! other way round. So the rule is defined once here and
//! `uplink_agent::authz` re-exports [`ConsentClass`] and delegates
//! [`ConsentGate::check`] to it: every pillar runs the *same* code, rather
//! than implementations that can drift apart.

use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::reachability::ConfigureCommand;
use uplink_proto::transport::{PeerCredentials, WindowsPeer};

/// Refusal text. Deliberately free of caller input, because it is returned
/// over IPC and may be logged.
const NEEDS_ELEVATION: &str = "this operation changes a machine-wide setting of the privileged \
                               agent and requires an elevated administrator token";
const NEEDS_INTERACTIVE: &str = "this operation makes the agent send or probe on your behalf and \
                                 requires an interactive signed-in user";
const NEEDS_IDENTITY: &str = "this operation requires an identified caller";

/// What a `Configure`-tier command does at the privilege boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentClass {
    /// Changes agent-local configuration only: no outbound traffic, no
    /// privileged effect outside the agent's own state.
    LocalSetting,
    /// Causes the agent to send or probe, or stores the destination it would
    /// use. Windows: any interactive user, bounded by the
    /// pillars' own egress guards.
    Egress,
    /// A standing machine-wide change to the privileged agent. Windows:
    /// elevated administrator or SYSTEM only. The fail-closed default.
    Privileged,
}

impl ConsentClass {
    /// Classifies a reachability `Configure` command, by name through
    /// [`ConsentPolicy`], so the two halves of the decision are separately
    /// enforced: [`command_name`] is exhaustive (a new variant is a *compile
    /// error*) and an unlisted name is [`Self::Privileged`] (a new variant
    /// that is named but not thought about still fails closed).
    pub fn of_reachability(command: &ConfigureCommand) -> Self {
        ConsentPolicy::class_for(command_name(command))
    }

    /// Whether a Windows token may run a command of this class, or the
    /// refusal text if not.
    fn windows_decision(self, peer: &WindowsPeer) -> Result<(), &'static str> {
        let privileged = peer.is_local_system || peer.is_elevated_admin;
        match self {
            Self::LocalSetting => Ok(()),
            Self::Egress if privileged || peer.is_interactive => Ok(()),
            Self::Egress => Err(NEEDS_INTERACTIVE),
            Self::Privileged if privileged => Ok(()),
            Self::Privileged => Err(NEEDS_ELEVATION),
        }
    }
}

/// The declarative classification of this pillar's `Configure` commands.
pub struct ConsentPolicy;

impl ConsentPolicy {
    /// The only commands that provably send nothing. A name may be added here
    /// only with an argument for why the command cannot make the agent probe.
    const LOCAL_SETTINGS: &'static [&'static str] = &[
        // Forgetting a target stops traffic; it never starts any.
        "RemoveTarget",
    ];

    /// Commands that make the agent probe a caller-chosen host. Admitted for
    /// any interactive Windows user; `ProbeLimits` bounds every
    /// target's volume and the target count regardless of who asked.
    const EGRESS: &'static [&'static str] = &["UpsertTarget", "RunNow"];

    /// Fails closed: anything named in neither list is
    /// [`ConsentClass::Privileged`], so a new command cannot ship with less
    /// than the strictest gate by omission.
    pub fn class_for(command: &str) -> ConsentClass {
        if Self::LOCAL_SETTINGS.contains(&command) {
            ConsentClass::LocalSetting
        } else if Self::EGRESS.contains(&command) {
            ConsentClass::Egress
        } else {
            ConsentClass::Privileged
        }
    }
}

/// Stable name of a reachability `Configure` command.
///
/// Exhaustive on purpose: adding a variant is a compile error here rather
/// than an operation that silently inherits another command's class. Also
/// used by `uplink_agent::authz` so the agent's table and this classifier
/// cannot name the same command differently.
pub fn command_name(command: &ConfigureCommand) -> &'static str {
    match command {
        ConfigureCommand::UpsertTarget(_) => "UpsertTarget",
        ConfigureCommand::RemoveTarget { .. } => "RemoveTarget",
        ConfigureCommand::RunNow { .. } => "RunNow",
    }
}

/// Enforces [`ConsentClass`] for the calling peer, after the tier check has
/// already passed.
pub struct ConsentGate;

impl ConsentGate {
    /// [`ConsentGate::check`] for a reachability `Configure` command.
    pub fn check_reachability(
        peer: Option<&PeerCredentials>,
        command: &ConfigureCommand,
    ) -> Result<(), RemoteError> {
        Self::check(peer, ConsentClass::of_reachability(command))
    }

    /// Windows: [`ConsentClass::LocalSetting`] for any caller the tier check
    /// admitted; [`ConsentClass::Egress`] for an interactive, elevated
    /// administrator or SYSTEM token (a non-interactive token is refused here
    /// even if the tier check were misconfigured); [`ConsentClass::Privileged`]
    /// for an elevated administrator or SYSTEM token only.
    ///
    /// Linux: always allowed here - the agent dispatcher already required the
    /// polkit action for the command's class, evaluated per request against
    /// the pinned (pid, start-time) subject, so a second check would add
    /// nothing.
    ///
    /// No peer at all (`None`, i.e. an in-process backend) fails closed for
    /// everything but `LocalSetting`: nothing identified the caller. The
    /// degraded in-process UI serves reads only, so this refuses no feature.
    pub fn check(peer: Option<&PeerCredentials>, class: ConsentClass) -> Result<(), RemoteError> {
        if class == ConsentClass::LocalSetting {
            return Ok(());
        }
        match peer {
            Some(PeerCredentials::Windows(peer)) => class.windows_decision(peer).map_err(denied),
            Some(PeerCredentials::Unix(_)) => Ok(()),
            None => Err(denied(NEEDS_IDENTITY)),
        }
    }
}

fn denied(reason: &'static str) -> RemoteError {
    RemoteError::new(ErrorCode::PermissionDenied, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::reachability::Target;
    use uplink_proto::transport::UnixPeer;

    fn token(system: bool, elevated: bool, interactive: bool) -> PeerCredentials {
        PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: system,
            is_elevated_admin: elevated,
            is_interactive: interactive,
        })
    }

    /// An interactive Windows token.
    fn windows(system: bool, elevated: bool) -> PeerCredentials {
        token(system, elevated, true)
    }

    /// A service, network or batch logon: no INTERACTIVE SID, not elevated.
    fn non_interactive() -> PeerCredentials {
        token(false, false, false)
    }

    fn unix() -> PeerCredentials {
        PeerCredentials::Unix(UnixPeer {
            pid: Some(1234),
            uid: 1000,
            gid: 1000,
            process_start_time: Some(5678),
        })
    }

    fn upsert() -> ConfigureCommand {
        ConfigureCommand::UpsertTarget(Target::new("t", "1.1.1.1"))
    }

    fn run_now() -> ConfigureCommand {
        ConfigureCommand::RunNow {
            target_id: "t".into(),
        }
    }

    #[test]
    fn sending_commands_are_classified_as_egress() {
        assert_eq!(
            ConsentClass::of_reachability(&upsert()),
            ConsentClass::Egress
        );
        assert_eq!(
            ConsentClass::of_reachability(&run_now()),
            ConsentClass::Egress
        );
        assert_eq!(
            ConsentClass::of_reachability(&ConfigureCommand::RemoveTarget {
                target_id: "t".into()
            }),
            ConsentClass::LocalSetting
        );
    }

    /// An interactive, unelevated Windows user may add a target
    /// and run it now - the agent acts on their behalf, bounded by
    /// `ProbeLimits`. A non-interactive token still may not.
    #[test]
    fn windows_egress_admits_an_interactive_user_but_not_a_non_interactive_token() {
        for command in [upsert(), run_now()] {
            assert!(
                ConsentGate::check_reachability(Some(&windows(false, false)), &command).is_ok(),
                "an interactive unelevated user may make the agent probe: {command:?}"
            );
            let err = ConsentGate::check_reachability(Some(&non_interactive()), &command)
                .expect_err("a non-interactive token must not make the agent probe");
            assert_eq!(err.code, ErrorCode::PermissionDenied);
            assert!(ConsentGate::check_reachability(Some(&windows(false, true)), &command).is_ok());
            assert!(
                ConsentGate::check_reachability(Some(&token(true, false, false)), &command).is_ok(),
                "SYSTEM is admitted without the INTERACTIVE SID"
            );
            // Linux already paid for this at the polkit prompt.
            assert!(ConsentGate::check_reachability(Some(&unix()), &command).is_ok());
            assert!(
                ConsentGate::check_reachability(None, &command).is_err(),
                "an unidentified caller cannot have consented"
            );
        }
    }

    /// `Privileged` keeps the stricter rule: an elevated administrator or
    /// SYSTEM token, and nothing less - an interactive user is refused.
    #[test]
    fn windows_privileged_needs_an_elevated_token() {
        let class = ConsentClass::Privileged;
        let err = ConsentGate::check(Some(&windows(false, false)), class)
            .expect_err("an unelevated interactive user must not make a privileged change");
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(err.message.contains("elevated administrator"));
        assert!(ConsentGate::check(Some(&non_interactive()), class).is_err());
        assert!(ConsentGate::check(Some(&windows(false, true)), class).is_ok());
        assert!(ConsentGate::check(Some(&token(true, false, false)), class).is_ok());
        assert!(ConsentGate::check(Some(&unix()), class).is_ok());
        assert!(ConsentGate::check(None, class).is_err());
    }

    /// A command that reaches the gate without an explicit decision must be
    /// refused, not allowed: the classification defaults to `Privileged`, so
    /// a future command added without thought gets the strictest gate.
    #[test]
    fn an_unclassified_command_defaults_to_privileged() {
        assert_eq!(
            ConsentPolicy::class_for("SomeNewSendingCommand"),
            ConsentClass::Privileged,
            "an unclassified command must fail closed"
        );
        assert!(
            ConsentGate::check(
                Some(&windows(false, false)),
                ConsentPolicy::class_for("SomeNewSendingCommand")
            )
            .is_err(),
            "and the gate must then refuse an unelevated interactive caller"
        );
        // Every named command is classified through the same function, so the
        // default is the one a new variant lands on.
        for command in [
            upsert(),
            ConfigureCommand::RemoveTarget {
                target_id: "t".into(),
            },
            run_now(),
        ] {
            assert_eq!(
                ConsentClass::of_reachability(&command),
                ConsentPolicy::class_for(command_name(&command))
            );
        }
    }

    #[test]
    fn local_settings_stay_unprompted_and_an_unknown_caller_fails_closed() {
        let remove = ConfigureCommand::RemoveTarget {
            target_id: "t".into(),
        };
        assert!(ConsentGate::check_reachability(Some(&windows(false, false)), &remove).is_ok());
        assert!(ConsentGate::check_reachability(None, &remove).is_ok());
        assert!(
            ConsentGate::check(None, ConsentClass::Egress).is_err(),
            "an unidentified caller cannot have consented"
        );
    }
}
