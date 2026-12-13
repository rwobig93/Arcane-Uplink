//! The safety policy as applied to `Act` requests, shared by the agent's
//! [`super::ActionsService`] and the Windows per-action UAC helper, so both
//! refuse exactly the same requests.
//!
//! Request checks see only what the client sent. [`TargetGuard`] applies the
//! same rules to what an executor resolved (the final path after reparse
//! resolution, the live process), which is the check that counts.

use super::executor::Account;
use uplink_core::entity_policy::{
    NormalPath, OsFlavor, PathEnv, PathPolicy, ProcessFacts, ProcessPolicy, ServiceOp,
    ServicePolicy, Verdict,
};
use uplink_proto::actions::{ActCommand, ActionErrorCode, ActionFailure};

/// Applies the entity policy to requests and resolved targets.
#[derive(Debug, Clone)]
pub struct ActionPolicy {
    env: PathEnv,
    os: OsFlavor,
}

impl ActionPolicy {
    pub fn new(env: PathEnv, os: OsFlavor) -> Self {
        Self { env, os }
    }

    pub fn os(&self) -> OsFlavor {
        self.os
    }

    /// The policy as seen by `account`: its own profile folder is the current
    /// one, so deleting files inside it needs no acknowledgement.
    pub fn for_account(&self, account: &Account) -> Self {
        self.with_current_profile(account.profile_dir())
    }

    pub fn with_current_profile(&self, profile: Option<String>) -> Self {
        Self {
            env: self.env.clone().with_current_profile(profile),
            os: self.os,
        }
    }

    /// Limits, path shape and the delete and service rules for everything the
    /// request names. Deleted paths and stopped services must pass the policy;
    /// inspected paths only need a valid absolute shape, because looking at a
    /// protected folder changes nothing. Processes are checked by the executor
    /// on live facts through [`TargetGuard::check_process`].
    pub fn check_request(&self, command: &ActCommand) -> Result<(), ActionFailure> {
        command.check_limits()?;
        let acknowledged = command.acknowledged_warning();
        match command {
            ActCommand::DeletePaths(delete) => delete
                .paths
                .iter()
                .try_for_each(|path| self.check_delete_path(path, acknowledged)),
            ActCommand::ForceDelete(force) => {
                force
                    .paths
                    .iter()
                    .try_for_each(|path| self.check_delete_path(path, acknowledged))?;
                force
                    .stop_services
                    .iter()
                    .try_for_each(|name| self.check_service(name, ServiceOp::Stop, acknowledged))
            }
            ActCommand::ControlService(control) => {
                self.check_service(&control.name, control.verb.op(), acknowledged)
            }
            ActCommand::FindLockHolders(query) => query
                .paths
                .iter()
                .try_for_each(|path| self.check_inspected_path(path)),
            ActCommand::MeasureTree(measure) => self.check_inspected_path(&measure.path),
            ActCommand::KillProcess(_) | ActCommand::ListDeletedOpenFiles => Ok(()),
        }
    }

    pub fn check_delete_path(&self, path: &str, acknowledged: bool) -> Result<(), ActionFailure> {
        Self::enforce(PathPolicy::check(path, &self.env, self.os), acknowledged)
    }

    pub fn check_inspected_path(&self, path: &str) -> Result<(), ActionFailure> {
        NormalPath::parse(path, self.os)
            .map(|_| ())
            .map_err(|refusal| ActionFailure::new(ActionErrorCode::Protected, refusal.message()))
    }

    pub fn check_service(
        &self,
        name: &str,
        op: ServiceOp,
        acknowledged: bool,
    ) -> Result<(), ActionFailure> {
        Self::enforce(ServicePolicy::check(name, op, self.os), acknowledged)
    }

    pub fn check_process(
        &self,
        facts: &ProcessFacts,
        acknowledged: bool,
    ) -> Result<(), ActionFailure> {
        Self::enforce(
            ProcessPolicy::check(facts, &self.env, self.os),
            acknowledged,
        )
    }

    /// `Denied` fails `Protected`; `Warn` without acknowledgement fails
    /// `NeedsAcknowledgement` with the reason.
    fn enforce(verdict: Verdict, acknowledged: bool) -> Result<(), ActionFailure> {
        match verdict {
            Verdict::Allowed => Ok(()),
            Verdict::Warn { .. } if acknowledged => Ok(()),
            Verdict::Warn { reason } => Err(ActionFailure::new(
                ActionErrorCode::NeedsAcknowledgement,
                reason,
            )),
            Verdict::Denied { reason } => {
                Err(ActionFailure::new(ActionErrorCode::Protected, reason))
            }
        }
    }
}

/// Handed to an executor with each job: it must pass every resolved target
/// through these checks before acting on it.
#[derive(Debug, Clone)]
pub struct TargetGuard {
    policy: ActionPolicy,
    acknowledged: bool,
}

impl TargetGuard {
    pub fn new(policy: ActionPolicy, acknowledged: bool) -> Self {
        Self {
            policy,
            acknowledged,
        }
    }

    pub fn os(&self) -> OsFlavor {
        self.policy.os()
    }

    /// A path about to be deleted, as the executor resolved it.
    pub fn check_path(&self, path: &str) -> Result<(), ActionFailure> {
        self.policy.check_delete_path(path, self.acknowledged)
    }

    pub fn check_service(&self, name: &str, op: ServiceOp) -> Result<(), ActionFailure> {
        self.policy.check_service(name, op, self.acknowledged)
    }

    /// A live process about to be ended.
    pub fn check_process(&self, facts: &ProcessFacts) -> Result<(), ActionFailure> {
        self.policy.check_process(facts, self.acknowledged)
    }

    /// The policy's verdict on a process without enforcing it, for reports
    /// that tell the user what could be ended (lock holders).
    pub fn process_verdict(&self, facts: &ProcessFacts) -> Verdict {
        ProcessPolicy::check(facts, &self.policy.env, self.policy.os)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::actions::{
        DeletePaths, ForceDelete, ForceDeleteFallback, MeasureTree, ServiceControl, ServiceVerb,
    };

    fn windows() -> ActionPolicy {
        ActionPolicy::new(PathEnv::windows(r"C:\Windows"), OsFlavor::Windows)
    }

    fn delete(path: &str, ack: bool) -> ActCommand {
        ActCommand::DeletePaths(DeletePaths {
            paths: vec![path.into()],
            acknowledge_warning: ack,
        })
    }

    #[test]
    fn protected_paths_and_services_are_refused() {
        let policy = windows();
        let err = policy
            .check_request(&delete(r"C:\Windows\System32", true))
            .unwrap_err();
        assert_eq!(err.code, ActionErrorCode::Protected);
        assert!(policy
            .check_request(&delete(r"D:\scratch\a.txt", false))
            .is_ok());

        let force = ActCommand::ForceDelete(ForceDelete {
            paths: vec![r"D:\scratch\a.txt".into()],
            terminate: Vec::new(),
            stop_services: vec!["RpcSs".into()],
            fallback: ForceDeleteFallback::Report,
            acknowledge_warning: true,
        });
        assert_eq!(
            policy.check_request(&force).unwrap_err().code,
            ActionErrorCode::Protected
        );
        let start = ActCommand::ControlService(ServiceControl {
            name: "RpcSs".into(),
            verb: ServiceVerb::Start,
            include_dependents: false,
            acknowledge_warning: false,
        });
        assert!(policy.check_request(&start).is_ok());
    }

    #[test]
    fn warnings_need_acknowledgement() {
        let policy = windows();
        // A whole application folder warns.
        let path = r"C:\Program Files\Some App";
        assert!(
            PathPolicy::check(path, &PathEnv::windows(r"C:\Windows"), OsFlavor::Windows)
                .needs_acknowledgement()
        );
        assert_eq!(
            policy.check_request(&delete(path, false)).unwrap_err().code,
            ActionErrorCode::NeedsAcknowledgement
        );
        assert!(policy.check_request(&delete(path, true)).is_ok());
    }

    #[test]
    fn the_requesting_users_own_profile_needs_no_acknowledgement() {
        let env = PathEnv::windows(r"C:\Windows")
            .with_profiles(vec![r"C:\Users\alice".into(), r"C:\Users\bob".into()]);
        let policy = ActionPolicy::new(env, OsFlavor::Windows)
            .with_current_profile(Some(r"C:\Users\alice".into()));
        assert!(policy
            .check_request(&delete(r"C:\Users\alice\Downloads\a.iso", false))
            .is_ok());
        assert_eq!(
            policy
                .check_request(&delete(r"C:\Users\bob\Downloads\a.iso", false))
                .unwrap_err()
                .code,
            ActionErrorCode::NeedsAcknowledgement
        );
    }

    #[test]
    fn inspecting_a_protected_folder_is_allowed_but_a_relative_path_is_not() {
        let policy = windows();
        let measure = |path: &str| {
            ActCommand::MeasureTree(MeasureTree {
                path: path.into(),
                depth: 1,
                top_files: 0,
            })
        };
        assert!(policy.check_request(&measure(r"C:\Windows")).is_ok());
        assert_eq!(
            policy
                .check_request(&measure(r"relative\x"))
                .unwrap_err()
                .code,
            ActionErrorCode::Protected
        );
    }

    #[test]
    fn the_guard_applies_the_acknowledgement_of_the_request() {
        let guard = TargetGuard::new(windows(), false);
        assert_eq!(
            guard
                .check_path(r"C:\Windows\explorer.exe")
                .unwrap_err()
                .code,
            ActionErrorCode::Protected
        );
        assert!(guard.check_path(r"D:\scratch\a.txt").is_ok());
    }
}
