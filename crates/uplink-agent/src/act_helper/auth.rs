//! Who may use the helper and for whom: the connecting peer must be the
//! agent account, the request's subject must still be the process the agent
//! saw, and polkit must authorise that subject for the action's class.

use std::sync::Arc;

use uplink_proto::actions::{ActClass, ActionErrorCode, ActionFailure};
use uplink_proto::transport::UnixPeer;

use super::protocol::Subject;
use crate::authz::{polkit_action_for_act, PolkitAuthority};

/// `SO_PEERCRED` of the accepted connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCred {
    pub uid: u32,
    pub pid: Option<u32>,
}

/// Admits only the agent's service account.
#[derive(Debug, Clone, Copy)]
pub struct PeerGate {
    agent_uid: u32,
}

impl PeerGate {
    pub fn new(agent_uid: u32) -> Self {
        Self { agent_uid }
    }

    pub fn admits(&self, peer: &PeerCred) -> bool {
        peer.uid == self.agent_uid
    }
}

/// A live process as the kernel reports it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservedSubject {
    pub start_time: u64,
    pub uid: u32,
}

/// Looks up a process by pid.
pub trait SubjectProbe: Send + Sync + 'static {
    fn observe(&self, pid: u32) -> Option<ObservedSubject>;
}

/// Reads `/proc/<pid>/stat` and `/proc/<pid>/status`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcSubjectProbe;

impl SubjectProbe for ProcSubjectProbe {
    fn observe(&self, pid: u32) -> Option<ObservedSubject> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let stat = uplink_osops::proc_stat::ProcStat::parse(&stat)?;
        if stat.has_exited() {
            return None;
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        Some(ObservedSubject {
            start_time: stat.start_ticks,
            uid: effective_uid(&status)?,
        })
    }
}

/// The effective uid from `/proc/<pid>/status` (`Uid: real effective saved
/// fs`), which is what `SO_PEERCRED` reported to the agent.
pub fn effective_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|ids| ids.split_whitespace().nth(1))
        .and_then(|uid| uid.parse().ok())
}

const SUBJECT_GONE: &str =
    "The Arcane Uplink app that asked for this is no longer running. Try again.";
const NOT_AUTHORISED: &str = "Authentication was refused or cancelled, so nothing was changed.";
const POLKIT_FAILED: &str =
    "Arcane Uplink could not confirm your permission because polkit did not answer. Try again.";

/// The checks the helper makes for the subject of every request.
#[derive(Clone)]
pub struct SubjectAuthority {
    polkit: Arc<dyn PolkitAuthority>,
    probe: Arc<dyn SubjectProbe>,
}

impl SubjectAuthority {
    pub fn new(polkit: Arc<dyn PolkitAuthority>, probe: Arc<dyn SubjectProbe>) -> Self {
        Self { polkit, probe }
    }

    /// The subject still runs with the start time and uid the agent saw.
    pub fn verify(&self, subject: &Subject) -> Result<(), ActionFailure> {
        match self.probe.observe(subject.pid) {
            Some(seen) if seen.start_time == subject.start_time && seen.uid == subject.uid => {
                Ok(())
            }
            _ => Err(ActionFailure::new(
                ActionErrorCode::TargetChanged,
                SUBJECT_GONE,
            )),
        }
    }

    /// polkit authorises the subject for `class`, with user interaction
    /// allowed. With `auth_admin_keep` the agent's own check has normally
    /// just been answered for the same subject, so no second prompt appears.
    pub async fn authorise(&self, subject: &Subject, class: ActClass) -> Result<(), ActionFailure> {
        let peer = UnixPeer {
            pid: Some(subject.pid),
            uid: subject.uid,
            gid: 0,
            process_start_time: Some(subject.start_time),
        };
        match self
            .polkit
            .check_authorization(polkit_action_for_act(class), &peer)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(ActionFailure::new(
                ActionErrorCode::AccessDenied,
                NOT_AUTHORISED,
            )),
            Err(err) => {
                tracing::warn!(%err, "polkit check failed in the action helper");
                Err(ActionFailure::new(
                    ActionErrorCode::AccessDenied,
                    POLKIT_FAILED,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_effective_uid_is_the_second_field() {
        let status = "Name:\tbash\nUmask:\t0022\nUid:\t1000\t1001\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(effective_uid(status), Some(1001));
        assert_eq!(effective_uid("Name:\tx\n"), None);
        assert_eq!(effective_uid("Uid:\t1000\n"), None);
    }

    #[test]
    fn only_the_agent_account_is_admitted() {
        let gate = PeerGate::new(998);
        assert!(gate.admits(&PeerCred {
            uid: 998,
            pid: Some(1)
        }));
        assert!(!gate.admits(&PeerCred { uid: 0, pid: None }));
        assert!(!gate.admits(&PeerCred {
            uid: 1000,
            pid: Some(1)
        }));
    }
}
