//! Ending a process: open it once, check its identity and the policy on the
//! live facts, then end it on the same handle.

use std::time::Duration;

use uplink_core::entity_policy::ProcessFacts;
use uplink_osops::process::{ProcessError, ProcessHandle, TerminateMode, DEFAULT_EXIT_TIMEOUT};
use uplink_osops::StartTime;
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, JobResult, KillMode, ProcessStart, ProcessTarget,
};

use super::errors::process_failure;
use super::service::ScmApi;
use crate::actions::policy::TargetGuard;

/// Windows ends processes immediately; there is no request to close that
/// every program honours.
pub(crate) const GRACEFUL_UNSUPPORTED: &str =
    "Windows ends processes immediately. Use End process instead.";

/// A process opened by pid and verified start time.
pub(crate) trait LiveProcess: Send {
    fn facts(&self) -> ProcessFacts;
    /// Ends the process and waits up to `timeout` for it to exit.
    fn terminate(&self, timeout: Duration) -> Result<(), ProcessError>;
}

/// Opens processes; the seam the tests replace.
pub(crate) trait ProcessApi: Send + Sync {
    fn open(&self, pid: u32, start: StartTime) -> Result<Box<dyn LiveProcess>, ProcessError>;
}

/// The live implementation over [`ProcessHandle`].
pub(crate) struct OsProcesses;

impl ProcessApi for OsProcesses {
    fn open(&self, pid: u32, start: StartTime) -> Result<Box<dyn LiveProcess>, ProcessError> {
        Ok(Box::new(OsProcess(ProcessHandle::open(pid, start)?)))
    }
}

struct OsProcess(ProcessHandle);

impl LiveProcess for OsProcess {
    fn facts(&self) -> ProcessFacts {
        self.0.facts()
    }

    fn terminate(&self, timeout: Duration) -> Result<(), ProcessError> {
        self.0.terminate(TerminateMode::Force, timeout).map(|_| ())
    }
}

pub(crate) fn start_time(start: ProcessStart) -> StartTime {
    match start {
        ProcessStart::EpochSeconds(seconds) => StartTime::EpochSeconds(seconds),
        ProcessStart::NativeTicks(ticks) => StartTime::NativeTicks(ticks),
    }
}

/// A process opened and cleared by the policy, ready to be ended.
pub(crate) struct ClearedProcess {
    pub process: Box<dyn LiveProcess>,
    pub name: String,
}

/// Ends processes for one job.
pub(crate) struct ProcessEnder<'a> {
    pub api: &'a dyn ProcessApi,
    pub scm: &'a dyn ScmApi,
    pub guard: &'a TargetGuard,
    /// The process that asked, which the policy warns about ending.
    pub caller_pid: Option<u32>,
    pub timeout: Duration,
}

impl<'a> ProcessEnder<'a> {
    pub(crate) fn new(
        api: &'a dyn ProcessApi,
        scm: &'a dyn ScmApi,
        guard: &'a TargetGuard,
        caller_pid: Option<u32>,
    ) -> Self {
        Self {
            api,
            scm,
            guard,
            caller_pid,
            timeout: DEFAULT_EXIT_TIMEOUT,
        }
    }

    /// The live facts with what only the agent knows filled in.
    pub(crate) fn facts_of(&self, process: &dyn LiveProcess) -> ProcessFacts {
        let mut facts = process.facts();
        facts.is_self_agent = facts.pid == std::process::id();
        facts.is_self_app = self.caller_pid == Some(facts.pid);
        facts
    }

    /// Opens `target` and applies the policy, without ending anything.
    pub(crate) fn clear(&self, target: &ProcessTarget) -> Result<ClearedProcess, ActionFailure> {
        let process = self
            .api
            .open(target.pid, start_time(target.start))
            .map_err(|error| process_failure(&error))?;
        let facts = self.facts_of(process.as_ref());
        if let Err(failure) = self.guard.check_process(&facts) {
            return Err(self.with_hosted_services(failure, target.pid));
        }
        let name = if facts.name.is_empty() {
            target.name.clone()
        } else {
            facts.name
        };
        Ok(ClearedProcess { process, name })
    }

    /// Ends a cleared process. One that already exited counts as ended.
    pub(crate) fn end(&self, cleared: &ClearedProcess, pid: u32) -> Result<(), ActionFailure> {
        match cleared.process.terminate(self.timeout) {
            Ok(()) | Err(ProcessError::NotFound) => Ok(()),
            Err(error) => {
                let failure = process_failure(&error);
                let failure = ActionFailure {
                    message: format!("{}: {}", cleared.name, failure.message),
                    ..failure
                };
                Err(if error == ProcessError::AccessDenied {
                    self.with_hosted_services(failure, pid)
                } else {
                    failure
                })
            }
        }
    }

    /// `KillProcess`.
    pub(crate) fn kill(
        &self,
        target: &ProcessTarget,
        mode: KillMode,
    ) -> Result<JobResult, ActionFailure> {
        if mode == KillMode::Graceful {
            return Err(ActionFailure::new(
                ActionErrorCode::Unsupported,
                GRACEFUL_UNSUPPORTED,
            ));
        }
        let cleared = self.clear(target)?;
        self.end(&cleared, target.pid)?;
        Ok(JobResult::Done)
    }

    /// A process that hosts services (`svchost.exe`) is usually better
    /// handled by stopping one of them, so the refusal names them.
    fn with_hosted_services(&self, mut failure: ActionFailure, pid: u32) -> ActionFailure {
        let hosted = match self.scm.hosted_by(pid) {
            Ok(names) if !names.is_empty() => names,
            _ => return failure,
        };
        if matches!(
            failure.code,
            ActionErrorCode::NeedsAcknowledgement
                | ActionErrorCode::Protected
                | ActionErrorCode::AccessDenied
        ) {
            failure.message = format!(
                "{} It runs these services: {}. Stop one of them instead if that is what you meant.",
                failure.message.trim_end(),
                hosted.join(", ")
            );
        }
        failure
    }
}
