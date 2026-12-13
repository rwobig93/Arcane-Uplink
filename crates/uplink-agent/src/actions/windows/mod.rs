//! The Windows executor. The agent runs as LocalSystem and performs every
//! action in-process; requests from an elevated app and from the per-action
//! UAC helper look the same here.
//!
//! - [`process`] - end a process on a verified handle.
//! - [`service`] - stop, start and restart services with their dependents.
//! - [`files`] - permanent delete, lock holders, force delete and removal at
//!   restart.
//! - [`measure`] - folder sizes with the service's rights.
//! - [`errors`] - the Win32 code table.
//! - [`scm`] - the live Service Control Manager calls.

mod errors;
mod files;
mod measure;
mod process;
mod scm;
mod service;
#[cfg(test)]
mod tests;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use async_trait::async_trait;
use uplink_osops::holders::{DeletedOpenScan, HolderError};
use uplink_osops::scan::CancelToken as ScanCancel;
use uplink_proto::actions::{
    ActCommand, ActionCapabilities, ActionErrorCode, ActionFailure, Availability, JobResult,
};

use self::files::{FileActions, FileOps, HolderSource, OsFiles, OsHolders};
use self::process::{OsProcesses, ProcessApi, ProcessEnder, GRACEFUL_UNSUPPORTED};
use self::scm::LiveScm;
use self::service::{ScmApi, ServiceController, WaitPolicy};
use super::executor::{CancelToken, EntityExecutor, ExecRequest, ProgressSink};

/// The failure a job returns once it stops for a cancel; the service
/// records the job as cancelled.
pub(crate) fn stopped() -> ActionFailure {
    ActionFailure::new(ActionErrorCode::Internal, "The action was cancelled.")
}

/// The OS seams one executor works through.
struct Parts {
    scm: Box<dyn ScmApi>,
    processes: Box<dyn ProcessApi>,
    files: Box<dyn FileOps>,
    holders: Box<dyn HolderSource>,
    wait: WaitPolicy,
}

impl Parts {
    fn run(
        &self,
        request: &ExecRequest,
        progress: &ProgressSink,
        cancel: &ScanCancel,
    ) -> Result<JobResult, ActionFailure> {
        let flag: &AtomicBool = cancel.flag();
        let guard = &request.guard;
        let services =
            || ServiceController::new(self.scm.as_ref(), guard, flag).with_wait(self.wait);
        let processes = ProcessEnder::new(
            self.processes.as_ref(),
            self.scm.as_ref(),
            guard,
            request.caller.pid,
        );
        let files = FileActions {
            files: self.files.as_ref(),
            holders: self.holders.as_ref(),
            processes,
            guard,
            cancel: flag,
            progress,
        };
        match &request.command {
            ActCommand::KillProcess(kill) => files.processes.kill(&kill.target, kill.mode),
            ActCommand::ControlService(control) => services().control(control),
            ActCommand::DeletePaths(delete) => files.delete(&delete.paths),
            ActCommand::FindLockHolders(query) => files.find_holders(&query.paths),
            ActCommand::ForceDelete(force) => files.force_delete(force, &mut services()),
            ActCommand::MeasureTree(tree) => measure::measure(self.files.as_ref(), tree, cancel),
            ActCommand::ListDeletedOpenFiles => Err(ActionFailure::new(
                ActionErrorCode::Unsupported,
                deleted_open_reason(),
            )),
        }
    }
}

fn deleted_open_reason() -> String {
    match DeletedOpenScan::run(&AtomicBool::new(false)) {
        Err(HolderError::Unsupported(reason)) => reason.to_string(),
        Ok(_) => "Windows does not list deleted files that are still open.".to_string(),
    }
}

/// Performs entity actions in the agent process on Windows.
pub struct WindowsEntityExecutor {
    parts: Arc<Parts>,
}

impl WindowsEntityExecutor {
    pub fn new() -> Self {
        Self::with_parts(
            Box::new(LiveScm),
            Box::new(OsProcesses),
            Box::new(OsFiles),
            Box::new(OsHolders),
        )
    }

    fn with_parts(
        scm: Box<dyn ScmApi>,
        processes: Box<dyn ProcessApi>,
        files: Box<dyn FileOps>,
        holders: Box<dyn HolderSource>,
    ) -> Self {
        Self {
            parts: Arc::new(Parts {
                scm,
                processes,
                files,
                holders,
                wait: WaitPolicy::default(),
            }),
        }
    }
}

impl Default for WindowsEntityExecutor {
    fn default() -> Self {
        Self::new()
    }
}

/// Aborts the task that forwards a job's cancel to the blocking work.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[async_trait]
impl EntityExecutor for WindowsEntityExecutor {
    fn capabilities(&self) -> ActionCapabilities {
        ActionCapabilities {
            graceful_kill: Availability::unsupported(GRACEFUL_UNSUPPORTED),
            deleted_open_files: Availability::unsupported(deleted_open_reason()),
            ..ActionCapabilities::all(Availability::Available)
        }
    }

    async fn run(
        &self,
        request: ExecRequest,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        let flag = ScanCancel::new();
        let forward = flag.clone();
        let _watcher = AbortOnDrop(tokio::spawn(async move {
            cancel.cancelled().await;
            forward.cancel();
        }));
        let parts = Arc::clone(&self.parts);
        tokio::task::spawn_blocking(move || parts.run(&request, &progress, &flag))
            .await
            .unwrap_or_else(|error| {
                tracing::error!(%error, "a Windows entity action panicked");
                Err(ActionFailure::new(
                    ActionErrorCode::Internal,
                    "Arcane Uplink could not finish this. Try again.",
                ))
            })
    }
}
