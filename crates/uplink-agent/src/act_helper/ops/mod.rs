//! The operations the root helper performs, one module per family:
//! [`process`] (end a process), [`units`] (systemd system services),
//! [`files`] (delete, lock holders, force delete, deleted-but-open files)
//! and [`measure`] (folder sizes).
//!
//! Every resolved target passes the request's [`TargetGuard`] before it is
//! acted on. The OS calls sit behind [`Primitives`] and
//! [`units::SystemdApi`], so the ordering rules run in tests on any host;
//! the real implementations are Linux only.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uplink_core::entity_policy::ProcessFacts;
use uplink_osops::delete::{DeleteProgress, DeleteReport as OsDeleteReport};
use uplink_osops::holders::{DeletedOpen, HolderReport};
use uplink_osops::process::{ProcessError, TerminateMode, Termination};
use uplink_osops::scan;
use uplink_proto::actions::{
    ActCommand, ActionCapabilities, ActionErrorCode, ActionFailure, Availability, JobResult,
    ProcessTarget,
};

use crate::actions::{CancelToken, EntityExecutor, ExecRequest, ProgressSink, TargetGuard};

pub mod convert;
pub mod files;
pub mod measure;
pub mod process;
#[cfg(target_os = "linux")]
pub mod system;
#[cfg(target_os = "linux")]
pub mod systemd_dbus;
pub mod units;

#[cfg(test)]
pub(crate) mod fake;

/// A process the helper opened and verified by start time.
pub trait LiveProcess: Send + Sync {
    fn facts(&self) -> ProcessFacts;
    fn terminate(
        &self,
        mode: TerminateMode,
        timeout: Duration,
    ) -> Result<Termination, ProcessError>;
}

/// The blocking OS calls the operations need. Callers run them on a
/// blocking thread.
pub trait Primitives: Send + Sync + 'static {
    /// Opens the process the caller named; fails when its start time no
    /// longer matches.
    fn open_process(&self, target: &ProcessTarget) -> Result<Box<dyn LiveProcess>, ActionFailure>;

    /// The `*.service` unit whose cgroup holds `pid`.
    fn service_of(&self, pid: u32) -> Option<String>;

    fn find_holders(
        &self,
        paths: &[String],
        cancel: &AtomicBool,
    ) -> Result<HolderReport, ActionFailure>;

    /// Opens `path` without following links, refuses network file systems,
    /// passes the verified path through `guard` and deletes it permanently.
    fn delete_path(
        &self,
        path: &str,
        guard: &TargetGuard,
        cancel: &AtomicBool,
        progress: &dyn Fn(DeleteProgress),
    ) -> Result<OsDeleteReport, ActionFailure>;

    fn deleted_open(&self, cancel: &AtomicBool) -> Result<Vec<DeletedOpen>, ActionFailure>;

    fn measure(
        &self,
        path: &str,
        depth: u8,
        top_files: u16,
        cancel: &scan::CancelToken,
    ) -> Result<scan::MeasuredTree, ActionFailure>;
}

/// Processes the helper must never end on anyone's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpsContext {
    /// The agent that connected (`SO_PEERCRED`).
    pub agent_pid: Option<u32>,
    pub helper_pid: u32,
}

impl OpsContext {
    /// `facts` completed with who the process is to Arcane Uplink.
    pub fn complete(&self, mut facts: ProcessFacts, caller_pid: Option<u32>) -> ProcessFacts {
        facts.is_self_agent |= facts.pid == self.helper_pid || Some(facts.pid) == self.agent_pid;
        facts.is_self_app |= Some(facts.pid) == caller_pid;
        facts
    }
}

/// What the helper can do; the agent reports this while the socket exists.
pub fn helper_capabilities() -> ActionCapabilities {
    ActionCapabilities {
        delete_at_restart: Availability::unsupported(
            uplink_osops::delete::RestartError::Unsupported.message(),
        ),
        ..ActionCapabilities::all(Availability::Available)
    }
}

/// Runs blocking work on the blocking pool, turning a panic into a failure.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ActionFailure> + Send + 'static,
) -> Result<T, ActionFailure> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|err| {
            tracing::error!(%err, "action helper operation panicked");
            Err(ActionFailure::new(
                ActionErrorCode::Internal,
                "The action helper could not finish this. Check the system journal.",
            ))
        })
}

/// A cancel flag for blocking code that follows `cancel`, for as long as the
/// returned guard lives.
pub(crate) struct CancelFlag {
    flag: Arc<AtomicBool>,
    scan: scan::CancelToken,
    task: tokio::task::JoinHandle<()>,
}

impl CancelFlag {
    pub fn follow(cancel: &CancelToken) -> Self {
        let flag = Arc::new(AtomicBool::new(cancel.is_cancelled()));
        let scan = scan::CancelToken::new();
        if cancel.is_cancelled() {
            scan.cancel();
        }
        let task = {
            let cancel = cancel.clone();
            let flag = Arc::clone(&flag);
            let scan = scan.clone();
            tokio::spawn(async move {
                cancel.cancelled().await;
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                scan.cancel();
            })
        };
        Self { flag, scan, task }
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    pub fn scan_token(&self) -> scan::CancelToken {
        self.scan.clone()
    }
}

impl Drop for CancelFlag {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The helper's operations.
pub struct LinuxOperations {
    primitives: Arc<dyn Primitives>,
    systemd: Arc<dyn units::SystemdApi>,
    context: OpsContext,
}

impl LinuxOperations {
    pub fn new(
        primitives: Arc<dyn Primitives>,
        systemd: Arc<dyn units::SystemdApi>,
        context: OpsContext,
    ) -> Self {
        Self {
            primitives,
            systemd,
            context,
        }
    }

    /// The real primitives and the system bus.
    #[cfg(target_os = "linux")]
    pub fn system(context: OpsContext) -> Self {
        Self::new(
            Arc::new(system::SystemPrimitives),
            Arc::new(systemd_dbus::ZbusSystemd::default()),
            context,
        )
    }
}

#[async_trait]
impl EntityExecutor for LinuxOperations {
    fn capabilities(&self) -> ActionCapabilities {
        helper_capabilities()
    }

    async fn run(
        &self,
        request: ExecRequest,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        let ExecRequest {
            command,
            caller,
            guard,
        } = request;
        let primitives = Arc::clone(&self.primitives);
        let units = units::UnitController::new(self.systemd.as_ref(), &guard);
        match command {
            ActCommand::KillProcess(kill) => {
                process::kill(primitives, self.context, caller.pid, kill, guard.clone()).await
            }
            ActCommand::ControlService(control) => units.control(&control, &cancel).await,
            ActCommand::DeletePaths(delete) => {
                files::delete_paths(primitives, delete.paths, guard.clone(), progress, &cancel)
                    .await
                    .map(JobResult::Deleted)
            }
            ActCommand::FindLockHolders(query) => {
                files::find_holders(
                    primitives,
                    self.context,
                    caller.pid,
                    guard.clone(),
                    query,
                    &cancel,
                )
                .await
            }
            ActCommand::ForceDelete(force) => {
                files::ForceDeleteRun {
                    primitives,
                    units: &units,
                    context: self.context,
                    caller_pid: caller.pid,
                    guard: guard.clone(),
                }
                .run(force, progress, &cancel)
                .await
            }
            ActCommand::MeasureTree(measure) => {
                measure::measure(primitives, measure, &cancel).await
            }
            ActCommand::ListDeletedOpenFiles => {
                files::deleted_open_files(primitives, &cancel).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_but_delete_at_restart_is_available() {
        let caps = helper_capabilities();
        assert!(caps.kill_process.is_available());
        assert!(caps.graceful_kill.is_available());
        assert!(caps.control_service.is_available());
        assert!(caps.deleted_open_files.is_available());
        assert!(matches!(
            caps.delete_at_restart,
            Availability::Unsupported { .. }
        ));
    }

    #[test]
    fn the_agent_the_helper_and_the_caller_are_recognised() {
        let context = OpsContext {
            agent_pid: Some(10),
            helper_pid: 20,
        };
        let facts = |pid| ProcessFacts {
            pid,
            ..ProcessFacts::default()
        };
        assert!(context.complete(facts(10), Some(30)).is_self_agent);
        assert!(context.complete(facts(20), Some(30)).is_self_agent);
        let caller = context.complete(facts(30), Some(30));
        assert!(caller.is_self_app && !caller.is_self_agent);
        let other = context.complete(facts(40), Some(30));
        assert!(!other.is_self_app && !other.is_self_agent);
    }
}
