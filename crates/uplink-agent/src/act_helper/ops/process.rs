//! Ending one process: open it by pid and start time, check the live facts
//! against the policy, then signal it through the verified handle.

use std::sync::Arc;

use uplink_osops::process::{ProcessError, TerminateMode, Termination, DEFAULT_EXIT_TIMEOUT};
use uplink_proto::actions::{ActionErrorCode, ActionFailure, JobResult, KillMode, KillProcess};

use super::{blocking, OpsContext, Primitives};
use crate::actions::TargetGuard;

pub const STILL_RUNNING: &str = "The process is still running. End it forcefully?";

pub fn mode(mode: KillMode) -> TerminateMode {
    match mode {
        KillMode::Graceful => TerminateMode::Graceful,
        KillMode::Force => TerminateMode::Force,
    }
}

/// Adds the owning service to a failure, so the user can stop the service
/// instead of fighting its restart policy.
fn with_service(mut failure: ActionFailure, service: Option<String>) -> ActionFailure {
    if let Some(service) = service {
        failure.message = format!(
            "{} It belongs to the service {service}; stopping the service may work better.",
            failure.message
        );
    }
    failure
}

pub async fn kill(
    primitives: Arc<dyn Primitives>,
    context: OpsContext,
    caller_pid: Option<u32>,
    kill: KillProcess,
    guard: TargetGuard,
) -> Result<JobResult, ActionFailure> {
    blocking(move || {
        let process = primitives.open_process(&kill.target)?;
        let facts = context.complete(process.facts(), caller_pid);
        guard.check_process(&facts)?;
        match process.terminate(mode(kill.mode), DEFAULT_EXIT_TIMEOUT) {
            Ok(Termination::Exited) => Ok(JobResult::Done),
            Ok(Termination::StillRunning) => Err(with_service(
                ActionFailure::new(ActionErrorCode::Timeout, STILL_RUNNING),
                primitives.service_of(facts.pid),
            )),
            Err(error @ ProcessError::Timeout) => Err(with_service(
                crate::actions::osops_errors::process_failure(&error),
                primitives.service_of(facts.pid),
            )),
            Err(error) => Err(crate::actions::osops_errors::process_failure(&error)),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act_helper::ops::fake::{guard, FakePrimitives, FakeProcess};
    use uplink_proto::actions::{ProcessStart, ProcessTarget};

    fn request(pid: u32, mode: KillMode) -> KillProcess {
        KillProcess {
            target: ProcessTarget {
                pid,
                start: ProcessStart::NativeTicks(100),
                name: "worker".into(),
                exe_path: None,
            },
            mode,
            acknowledge_warning: false,
        }
    }

    fn context() -> OpsContext {
        OpsContext {
            agent_pid: Some(2),
            helper_pid: 3,
        }
    }

    #[tokio::test]
    async fn a_graceful_end_that_does_not_exit_offers_force_and_names_the_service() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_process(FakeProcess::new(500, "worker").still_running());
        primitives.set_service(500, "worker.service");
        let failure = kill(
            primitives.clone(),
            context(),
            Some(9),
            request(500, KillMode::Graceful),
            guard(false),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Timeout);
        assert!(failure.message.starts_with(STILL_RUNNING));
        assert!(failure.message.contains("worker.service"));
    }

    #[tokio::test]
    async fn protected_processes_are_never_signalled() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_process(FakeProcess::new(1, "systemd"));
        primitives.add_process(FakeProcess::new(2, "uplink-agent"));
        for pid in [1, 2] {
            let failure = kill(
                primitives.clone(),
                context(),
                Some(9),
                request(pid, KillMode::Force),
                guard(true),
            )
            .await
            .unwrap_err();
            assert_eq!(failure.code, ActionErrorCode::Protected, "{pid}");
        }
        assert!(primitives.signalled().is_empty());
    }

    #[tokio::test]
    async fn the_app_itself_needs_acknowledgement() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_process(FakeProcess::new(9, "uplink-ui"));
        let failure = kill(
            primitives.clone(),
            context(),
            Some(9),
            request(9, KillMode::Force),
            guard(false),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::NeedsAcknowledgement);
        assert!(primitives.signalled().is_empty());
        kill(
            primitives.clone(),
            context(),
            Some(9),
            request(9, KillMode::Force),
            guard(true),
        )
        .await
        .unwrap();
        assert_eq!(primitives.signalled(), vec![(9, TerminateMode::Force)]);
    }
}
