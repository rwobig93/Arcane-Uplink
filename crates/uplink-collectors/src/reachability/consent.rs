//! Consent gate for `Configure`-tier commands that make the privileged agent
//! send or probe (security review findings F3 and F4).
//!
//! Windows admits any *interactive* token to `Configure`, while Linux gates
//! the same tier behind polkit `auth_admin`, so the two platforms enforced
//! materially different trust levels for identical operations (F4). Product
//! decision (2026-09-15): on Windows, ordinary settings changes stay
//! unprompted and only the subset that makes the LocalSystem agent *send* or
//! *probe* additionally requires an elevated/consented token; Linux is
//! unchanged.
//!
//! # Why the rule lives in this crate
//!
//! The reachability pillar's configure boundary is
//! [`ReachabilityBackend::handle`](crate::reachability::service::ReachabilityBackend),
//! which is here, and `uplink-agent` depends on `uplink-collectors`, not the
//! other way round. So the rule is defined once here and
//! `uplink_agent::authz` re-exports [`ConsentClass`] and delegates
//! [`ConsentGate::check`] to it: the alerts pillar's remote channels and this
//! pillar's probes run the *same* code, rather than two implementations that
//! can drift apart.

use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::reachability::ConfigureCommand;
use uplink_proto::transport::PeerCredentials;

/// Refusal text. Deliberately free of caller input, because it is returned
/// over IPC and may be logged.
const NEEDS_ELEVATION: &str = "this operation makes the agent send or probe on your behalf and \
                               requires an elevated administrator token";
const NEEDS_IDENTITY: &str = "this operation makes the agent send or probe on your behalf and \
                              requires an identified caller";

/// What a `Configure`-tier command does at the privilege boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentClass {
    /// Changes agent-local configuration only: no outbound traffic, no
    /// privileged effect outside the agent's own state.
    LocalSetting,
    /// Causes the agent to send or probe, or stores the destination it would
    /// use. Requires elevation or consent on Windows.
    Egress,
}

impl ConsentClass {
    /// Classifies a reachability `Configure` command, by name through
    /// [`ConsentPolicy`], so the two halves of the decision are separately
    /// enforced: [`command_name`] is exhaustive (a new variant is a *compile
    /// error*) and an unlisted name is [`Self::Egress`] (a new variant that
    /// is named but not thought about still fails closed).
    pub fn of_reachability(command: &ConfigureCommand) -> Self {
        ConsentPolicy::class_for(command_name(command))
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

    /// Fails closed: anything not named in [`Self::LOCAL_SETTINGS`] is
    /// treated as egress, so a sending command cannot ship unguarded by
    /// omission.
    pub fn class_for(command: &str) -> ConsentClass {
        if Self::LOCAL_SETTINGS.contains(&command) {
            ConsentClass::LocalSetting
        } else {
            ConsentClass::Egress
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

    /// Windows: [`ConsentClass::Egress`] needs an elevated administrator (or
    /// SYSTEM) token, matching Linux's `auth_admin`; everything else is
    /// allowed for any caller the tier check admitted.
    ///
    /// Linux: always allowed here - `Configure` already required the polkit
    /// action `dev.arcaneuplink.configure` (default `auth_admin`), evaluated
    /// per request against the pinned (pid, start-time) subject, so a second
    /// prompt would add nothing.
    ///
    /// No peer at all (`None`, i.e. an in-process backend) fails closed for
    /// `Egress`: nothing identified the caller, so nothing consented. The
    /// degraded in-process UI serves reads only, so this refuses no feature.
    pub fn check(peer: Option<&PeerCredentials>, class: ConsentClass) -> Result<(), RemoteError> {
        if class == ConsentClass::LocalSetting {
            return Ok(());
        }
        match peer {
            Some(PeerCredentials::Windows(peer)) => {
                if peer.is_local_system || peer.is_elevated_admin {
                    Ok(())
                } else {
                    Err(denied(NEEDS_ELEVATION))
                }
            }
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
    use uplink_proto::transport::{UnixPeer, WindowsPeer};

    fn windows(system: bool, elevated: bool) -> PeerCredentials {
        PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: system,
            is_elevated_admin: elevated,
            is_interactive: true,
        })
    }

    fn unix() -> PeerCredentials {
        PeerCredentials::Unix(UnixPeer {
            pid: Some(1234),
            uid: 1000,
            gid: 1000,
            process_start_time: Some(5678),
        })
    }

    #[test]
    fn sending_commands_are_classified_as_egress() {
        assert_eq!(
            ConsentClass::of_reachability(&ConfigureCommand::UpsertTarget(Target::new(
                "t", "1.1.1.1"
            ))),
            ConsentClass::Egress
        );
        assert_eq!(
            ConsentClass::of_reachability(&ConfigureCommand::RunNow {
                target_id: "t".into()
            }),
            ConsentClass::Egress
        );
        assert_eq!(
            ConsentClass::of_reachability(&ConfigureCommand::RemoveTarget {
                target_id: "t".into()
            }),
            ConsentClass::LocalSetting
        );
    }

    #[test]
    fn windows_egress_needs_an_elevated_token() {
        let run_now = ConfigureCommand::RunNow {
            target_id: "t".into(),
        };
        let err = ConsentGate::check_reachability(Some(&windows(false, false)), &run_now)
            .expect_err("an unelevated interactive user must not make the agent probe");
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(ConsentGate::check_reachability(Some(&windows(false, true)), &run_now).is_ok());
        assert!(ConsentGate::check_reachability(Some(&windows(true, false)), &run_now).is_ok());
        // Linux already paid for this at the polkit prompt.
        assert!(ConsentGate::check_reachability(Some(&unix()), &run_now).is_ok());
    }

    /// A command that reaches the gate without an explicit decision must be
    /// refused, not allowed: the classification defaults to egress, so a
    /// future sending command added without thought is still gated.
    #[test]
    fn an_unclassified_command_defaults_to_requiring_consent() {
        assert_eq!(
            ConsentPolicy::class_for("SomeNewSendingCommand"),
            ConsentClass::Egress,
            "an unclassified command must fail closed"
        );
        assert!(
            ConsentGate::check(
                Some(&windows(false, false)),
                ConsentPolicy::class_for("SomeNewSendingCommand")
            )
            .is_err(),
            "and the gate must then refuse an unelevated caller"
        );
        // Every named command is classified through the same function, so the
        // default is the one a new variant lands on.
        for command in [
            ConfigureCommand::UpsertTarget(Target::new("t", "1.1.1.1")),
            ConfigureCommand::RemoveTarget {
                target_id: "t".into(),
            },
            ConfigureCommand::RunNow {
                target_id: "t".into(),
            },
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
