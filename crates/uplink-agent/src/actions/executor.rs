//! The seam the OS-specific executors implement, and the identity of the
//! caller a job runs for.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use uplink_proto::actions::{
    ActCommand, ActionCapabilities, ActionErrorCode, ActionFailure, Availability, JobProgress,
    JobResult,
};
use uplink_proto::transport::PeerCredentials;

use super::policy::TargetGuard;

/// Cancellation of one job; the executor checks it between items.
pub type CancelToken = CancellationToken;

/// The OS account a request came from, taken from the transport, never from
/// the request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Account {
    Sid(String),
    Uid(u32),
}

impl fmt::Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Account::Sid(sid) => f.write_str(sid),
            Account::Uid(uid) => write!(f, "{uid}"),
        }
    }
}

/// Who a job runs for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerIdentity {
    pub account: Account,
    pub pid: Option<u32>,
    /// Linux `/proc/<pid>/stat` start time of the peer.
    pub start_time: Option<u64>,
    /// Windows elevated administrator token, or Linux root.
    pub elevated: bool,
    /// Windows LocalSystem, or Linux root.
    pub system: bool,
}

impl CallerIdentity {
    pub fn of(peer: &PeerCredentials) -> Self {
        match peer {
            PeerCredentials::Windows(peer) => Self {
                account: Account::Sid(peer.user_sid.clone()),
                pid: Some(peer.pid),
                start_time: None,
                elevated: peer.is_elevated_admin || peer.is_local_system,
                system: peer.is_local_system,
            },
            PeerCredentials::Unix(peer) => Self {
                account: Account::Uid(peer.uid),
                pid: peer.pid,
                start_time: peer.process_start_time,
                elevated: peer.uid == 0,
                system: peer.uid == 0,
            },
        }
    }

    /// Jobs belong to the account, so the same user's elevated and unelevated
    /// processes see the same jobs.
    pub fn owner_key(&self) -> String {
        match &self.account {
            Account::Sid(sid) => format!("win:{sid}"),
            Account::Uid(uid) => format!("unix:{uid}"),
        }
    }
}

/// One job handed to an executor.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub command: ActCommand,
    pub caller: CallerIdentity,
    /// The executor passes every resolved target through this guard before
    /// acting on it.
    pub guard: TargetGuard,
}

/// Where an executor reports progress; cheap to clone.
#[derive(Clone)]
pub struct ProgressSink(Arc<dyn Fn(JobProgress) + Send + Sync>);

impl ProgressSink {
    pub fn new(report: impl Fn(JobProgress) + Send + Sync + 'static) -> Self {
        Self(Arc::new(report))
    }

    /// A sink that drops every report.
    pub fn discard() -> Self {
        Self::new(|_| {})
    }

    pub fn report(&self, progress: JobProgress) {
        (self.0)(progress)
    }
}

impl fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressSink")
    }
}

/// Performs entity actions for the agent. Implementations live with each OS
/// (the Windows agent itself, the Linux root helper client).
#[async_trait]
pub trait EntityExecutor: Send + Sync + 'static {
    fn capabilities(&self) -> ActionCapabilities;

    /// Runs one job. Must stop between items once `cancel` fires, and must
    /// check every resolved target with `request.guard` first.
    async fn run(
        &self,
        request: ExecRequest,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<JobResult, ActionFailure>;
}

/// The executor of a build that cannot perform entity actions.
#[derive(Debug, Clone, Default)]
pub struct NullExecutor;

impl NullExecutor {
    pub const REASON: &'static str =
        "This version of the Arcane Uplink service can't do this on this computer.";
}

#[async_trait]
impl EntityExecutor for NullExecutor {
    fn capabilities(&self) -> ActionCapabilities {
        ActionCapabilities::all(Availability::unsupported(Self::REASON))
    }

    async fn run(
        &self,
        _request: ExecRequest,
        _progress: ProgressSink,
        _cancel: CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        Err(ActionFailure::new(
            ActionErrorCode::Unsupported,
            Self::REASON,
        ))
    }
}

/// The executor for this OS: on Windows the agent acts in-process; on Linux
/// it forwards to the root action helper; other builds without an executor
/// answer `Unsupported` through [`NullExecutor`].
pub fn platform_executor() -> Arc<dyn EntityExecutor> {
    #[cfg(windows)]
    return Arc::new(super::windows::WindowsEntityExecutor::new());
    #[cfg(target_os = "linux")]
    return Arc::new(super::linux::LinuxEntityExecutor::system());
    #[cfg(not(any(windows, target_os = "linux")))]
    Arc::new(NullExecutor)
}

/// A scriptable executor for tests.
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    pub(crate) struct FakeExecutor {
        pub capabilities: ActionCapabilities,
        /// Items the job walks through, one `step` apart.
        pub items: u64,
        pub step: Duration,
        pub result: Result<JobResult, ActionFailure>,
        pub calls: AtomicUsize,
        pub items_done: AtomicUsize,
        /// A process the fake resolves and passes through the guard.
        pub resolved_process: Option<uplink_core::entity_policy::ProcessFacts>,
    }

    impl FakeExecutor {
        pub fn quick() -> Self {
            Self {
                capabilities: ActionCapabilities::all(Availability::Available),
                items: 1,
                step: Duration::ZERO,
                result: Ok(JobResult::Done),
                calls: AtomicUsize::new(0),
                items_done: AtomicUsize::new(0),
                resolved_process: None,
            }
        }

        pub fn slow(items: u64, step: Duration) -> Self {
            Self {
                items,
                step,
                ..Self::quick()
            }
        }

        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl EntityExecutor for FakeExecutor {
        fn capabilities(&self) -> ActionCapabilities {
            self.capabilities.clone()
        }

        async fn run(
            &self,
            request: ExecRequest,
            progress: ProgressSink,
            cancel: CancelToken,
        ) -> Result<JobResult, ActionFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(facts) = &self.resolved_process {
                request.guard.check_process(facts)?;
            }
            for done in 0..self.items {
                if cancel.is_cancelled() {
                    return Err(ActionFailure::new(ActionErrorCode::Internal, "Stopped."));
                }
                if !self.step.is_zero() {
                    tokio::time::sleep(self.step).await;
                }
                self.items_done.fetch_add(1, Ordering::SeqCst);
                progress.report(JobProgress {
                    items_done: done + 1,
                    items_total: Some(self.items),
                    ..JobProgress::default()
                });
            }
            self.result.clone()
        }
    }
}
