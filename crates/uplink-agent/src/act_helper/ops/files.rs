//! Permanent deletes, lock holders, force deletes and deleted-but-open
//! files.
//!
//! A force delete never ends a process or stops a service only because the
//! client named it: the holders are looked up again and every target must
//! still be one of them (same pid and start time), or one of their services,
//! before anything is touched.

use std::collections::HashSet;
use std::sync::Arc;

use uplink_core::entity_policy::ServiceOp;
use uplink_osops::holders::{prefix_match, strip_deleted_suffix, Holder, HolderReport};
use uplink_osops::process::{ProcessError, TerminateMode, DEFAULT_EXIT_TIMEOUT};
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, DeleteReport, ForceDelete, ForceDeleteFallback, HolderPolicy,
    JobProgress, JobResult, LockHolderQuery, PathFailure, ServiceVerb,
};

use super::units::UnitController;
use super::{blocking, convert, CancelFlag, LiveProcess, OpsContext, Primitives};
use crate::actions::{CancelToken, ProgressSink, TargetGuard};

pub const STILL_OPEN_NOTE: &str = "Space is freed when these programs close the files.";
const HOLDER_GONE: &str =
    "The programs using these files changed. Look for programs using them again and retry.";

/// Deletes every path in turn; per-path refusals become report entries, so
/// one locked or protected path does not hide what happened to the rest.
pub async fn delete_paths(
    primitives: Arc<dyn Primitives>,
    paths: Vec<String>,
    guard: TargetGuard,
    progress: ProgressSink,
    cancel: &CancelToken,
) -> Result<DeleteReport, ActionFailure> {
    let flag = CancelFlag::follow(cancel);
    let cancelled = flag.flag();
    let total = paths.len() as u64;
    blocking(move || {
        let mut tally = convert::DeleteTally::default();
        for path in &paths {
            if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            let (items, bytes) = (tally.items(), tally.bytes());
            let report = |step: uplink_osops::delete::DeleteProgress| {
                progress.report(JobProgress {
                    items_done: items + step.items,
                    items_total: (total > 1).then_some(total),
                    bytes_done: bytes + step.bytes,
                    current: step.current,
                })
            };
            match primitives.delete_path(path, &guard, &cancelled, &report) {
                Ok(deleted) => tally.add(&deleted),
                Err(failure) => tally.fail(PathFailure {
                    path: path.clone(),
                    code: failure.code,
                    message: failure.message,
                }),
            }
        }
        Ok(tally.finish())
    })
    .await
}

/// The process policy for one holder. A lock-holder query never carries an
/// acknowledgement, so a warning comes back as `NeedsAcknowledgement`.
fn holder_policy(
    guard: &TargetGuard,
    context: OpsContext,
    caller_pid: Option<u32>,
    holder: &Holder,
) -> HolderPolicy {
    let facts = context.complete(convert::holder_facts(holder), caller_pid);
    match guard.check_process(&facts) {
        Ok(()) => HolderPolicy::Allowed,
        Err(failure) if failure.code == ActionErrorCode::NeedsAcknowledgement => {
            HolderPolicy::Warn {
                reason: failure.message,
            }
        }
        Err(failure) => HolderPolicy::Denied {
            reason: failure.message,
        },
    }
}

pub async fn find_holders(
    primitives: Arc<dyn Primitives>,
    context: OpsContext,
    caller_pid: Option<u32>,
    guard: TargetGuard,
    query: LockHolderQuery,
    cancel: &CancelToken,
) -> Result<JobResult, ActionFailure> {
    let flag = CancelFlag::follow(cancel);
    let cancelled = flag.flag();
    blocking(move || {
        let report = primitives.find_holders(&query.paths, &cancelled)?;
        Ok(JobResult::LockHolders(convert::lock_holders(
            report,
            |holder| holder_policy(&guard, context, caller_pid, holder),
        )))
    })
    .await
}

pub async fn deleted_open_files(
    primitives: Arc<dyn Primitives>,
    cancel: &CancelToken,
) -> Result<JobResult, ActionFailure> {
    let flag = CancelFlag::follow(cancel);
    let cancelled = flag.flag();
    blocking(move || {
        let files = primitives.deleted_open(&cancelled)?;
        Ok(JobResult::DeletedOpenFiles(convert::deleted_open(files)))
    })
    .await
}

/// One force delete: verify, stop services, end processes, delete, report
/// what is still open.
pub struct ForceDeleteRun<'a> {
    pub primitives: Arc<dyn Primitives>,
    pub units: &'a UnitController<'a>,
    pub context: OpsContext,
    pub caller_pid: Option<u32>,
    pub guard: TargetGuard,
}

impl ForceDeleteRun<'_> {
    pub async fn run(
        self,
        force: ForceDelete,
        progress: ProgressSink,
        cancel: &CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        if force.fallback == ForceDeleteFallback::DeleteAtRestart {
            return Err(ActionFailure::new(
                ActionErrorCode::Unsupported,
                uplink_osops::delete::RestartError::Unsupported.message(),
            ));
        }
        let processes = self.verify(&force, cancel).await?;

        // Services first: their main processes may be among the holders and
        // systemd would restart them if they were only killed.
        let mut services = Vec::with_capacity(force.stop_services.len());
        for name in &force.stop_services {
            let unit = self.units.resolve(name, ServiceOp::Stop).await?;
            let dependents = self.units.active_dependents(&unit, ServiceOp::Stop).await?;
            if !dependents.is_empty() {
                let mut failure = ActionFailure::new(
                    ActionErrorCode::DependentsRunning,
                    format!(
                        "Other units depend on {} and would stop too: {}. Stop them first.",
                        unit.id,
                        dependents.join(", ")
                    ),
                );
                failure.dependents = dependents;
                return Err(failure);
            }
            services.push(unit.id);
        }
        for name in &services {
            if cancel.is_cancelled() {
                return Err(stopped());
            }
            self.units
                .run(ServiceVerb::Stop, name, ServiceOp::Stop)
                .await?;
        }
        blocking(move || {
            for process in &processes {
                match process.terminate(TerminateMode::Force, DEFAULT_EXIT_TIMEOUT) {
                    Ok(_) | Err(ProcessError::NotFound) => {}
                    Err(error) => {
                        return Err(crate::actions::osops_errors::process_failure(&error))
                    }
                }
            }
            Ok(())
        })
        .await?;
        if cancel.is_cancelled() {
            return Err(stopped());
        }

        let mut report = delete_paths(
            Arc::clone(&self.primitives),
            force.paths.clone(),
            self.guard.clone(),
            progress,
            cancel,
        )
        .await?;
        let still_open = self.still_open(&force.paths, cancel).await;
        if still_open > 0 {
            report.failures.push(PathFailure {
                path: force.paths[0].clone(),
                code: ActionErrorCode::InUse,
                message: format!(
                    "{still_open} deleted {} still open in other programs. {STILL_OPEN_NOTE}",
                    if still_open == 1 {
                        "file is"
                    } else {
                        "files are"
                    }
                ),
            });
        }
        Ok(JobResult::Deleted(report))
    }

    /// Re-runs the holder lookup and opens every process to end, checking
    /// each against the current holders and the policy. Nothing is ended
    /// here.
    async fn verify(
        &self,
        force: &ForceDelete,
        cancel: &CancelToken,
    ) -> Result<Vec<Box<dyn LiveProcess>>, ActionFailure> {
        for name in &force.stop_services {
            self.guard.check_service(name, ServiceOp::Stop)?;
        }
        let primitives = Arc::clone(&self.primitives);
        let paths = force.paths.clone();
        let targets = force.terminate.clone();
        let services = force.stop_services.clone();
        let guard = self.guard.clone();
        let (context, caller_pid) = (self.context, self.caller_pid);
        let flag = CancelFlag::follow(cancel);
        let cancelled = flag.flag();
        blocking(move || {
            let report = primitives.find_holders(&paths, &cancelled)?;
            check_targets(&report, &targets, &services)?;
            let mut opened = Vec::with_capacity(targets.len());
            for target in &targets {
                let process = primitives.open_process(target)?;
                let facts = context.complete(process.facts(), caller_pid);
                guard.check_process(&facts)?;
                opened.push(process);
            }
            Ok(opened)
        })
        .await
    }

    /// Deleted files under `paths` that some process still holds open.
    async fn still_open(&self, paths: &[String], cancel: &CancelToken) -> usize {
        let primitives = Arc::clone(&self.primitives);
        let paths = paths.to_vec();
        let flag = CancelFlag::follow(cancel);
        let cancelled = flag.flag();
        blocking(move || {
            let files = primitives.deleted_open(&cancelled)?;
            Ok(files
                .iter()
                .filter(|file| {
                    let (path, _) = strip_deleted_suffix(&file.path);
                    paths.iter().any(|target| prefix_match(path, target, false))
                })
                .count())
        })
        .await
        .unwrap_or(0)
    }
}

fn stopped() -> ActionFailure {
    ActionFailure::new(ActionErrorCode::Internal, "The action was stopped.")
}

/// Every target must be a current holder with the same start time, and
/// every service one a current holder runs in.
pub fn check_targets(
    report: &HolderReport,
    targets: &[uplink_proto::actions::ProcessTarget],
    services: &[String],
) -> Result<(), ActionFailure> {
    let holders: HashSet<(u32, uplink_osops::StartTime)> = report
        .holders
        .iter()
        .map(|holder| (holder.pid, holder.start))
        .collect();
    let held_services: HashSet<&str> = report
        .holders
        .iter()
        .flat_map(|holder| holder.services.iter().map(String::as_str))
        .collect();
    let stale_process = targets
        .iter()
        .any(|target| !holders.contains(&(target.pid, convert::start_time(target.start))));
    let stale_service = services
        .iter()
        .any(|name| !held_services.contains(name.as_str()));
    if stale_process || stale_service {
        return Err(ActionFailure::new(
            ActionErrorCode::TargetChanged,
            HOLDER_GONE,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act_helper::ops::fake::{guard, holder, FakePrimitives, FakeProcess, FakeSystemd};
    use uplink_osops::holders::{DeletedOpen, OpenFd};
    use uplink_osops::StartTime;
    use uplink_proto::actions::{ProcessStart, ProcessTarget};

    fn context() -> OpsContext {
        OpsContext {
            agent_pid: Some(2),
            helper_pid: 3,
        }
    }

    fn target(pid: u32, ticks: u64) -> ProcessTarget {
        ProcessTarget {
            pid,
            start: ProcessStart::NativeTicks(ticks),
            name: "editor".into(),
            exe_path: None,
        }
    }

    fn force(terminate: Vec<ProcessTarget>, services: Vec<String>) -> ForceDelete {
        ForceDelete {
            paths: vec!["/home/alice/report.odt".into()],
            terminate,
            stop_services: services,
            fallback: ForceDeleteFallback::Report,
            acknowledge_warning: false,
        }
    }

    async fn run(
        primitives: &Arc<FakePrimitives>,
        systemd: &FakeSystemd,
        force: ForceDelete,
    ) -> Result<JobResult, ActionFailure> {
        // Another user's files warn without a current profile; the user
        // acknowledged that.
        let guard = guard(true);
        let units = UnitController::new(systemd, &guard);
        ForceDeleteRun {
            primitives: primitives.clone(),
            units: &units,
            context: context(),
            caller_pid: Some(9),
            guard: guard.clone(),
        }
        .run(force, ProgressSink::discard(), &CancelToken::new())
        .await
    }

    #[tokio::test]
    async fn a_stale_holder_ends_nothing() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_process(FakeProcess::new(700, "editor"));
        primitives.add_holder(holder(700, 101, &["/home/alice/report.odt"], &[]));
        let systemd = FakeSystemd::default();
        // Same pid, different start: the process the client saw is gone.
        let failure = run(&primitives, &systemd, force(vec![target(700, 100)], vec![]))
            .await
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::TargetChanged);
        assert!(primitives.signalled().is_empty());
        assert!(primitives.deleted().is_empty());
    }

    #[tokio::test]
    async fn a_service_no_holder_runs_in_is_refused() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_holder(holder(
            700,
            100,
            &["/home/alice/report.odt"],
            &["a.service"],
        ));
        let systemd = FakeSystemd::default();
        systemd.unit("b.service", "active", &[], &[]);
        let failure = run(
            &primitives,
            &systemd,
            force(vec![], vec!["b.service".into()]),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::TargetChanged);
        assert!(systemd.jobs().is_empty());
    }

    #[tokio::test]
    async fn a_force_delete_stops_ends_deletes_and_counts_what_is_still_open() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_process(FakeProcess::new(700, "editor"));
        primitives.add_holder(holder(
            700,
            100,
            &["/home/alice/report.odt"],
            &["indexer.service"],
        ));
        primitives.set_delete_result(3, 4096);
        primitives.add_deleted_open(DeletedOpen {
            path: "/home/alice/report.odt/part (deleted)".into(),
            bytes: 10,
            holders: vec![OpenFd {
                pid: 800,
                start: StartTime::NativeTicks(1),
                name: "viewer".into(),
                fd: 4,
            }],
        });
        primitives.add_deleted_open(DeletedOpen {
            path: "/home/bob/elsewhere (deleted)".into(),
            bytes: 10,
            holders: Vec::new(),
        });
        let systemd = FakeSystemd::default();
        systemd.unit("indexer.service", "active", &[], &[]);
        let result = run(
            &primitives,
            &systemd,
            force(vec![target(700, 100)], vec!["indexer.service".into()]),
        )
        .await
        .unwrap();
        assert_eq!(
            systemd.jobs(),
            vec![(ServiceVerb::Stop, "indexer.service".into())]
        );
        assert_eq!(primitives.signalled(), vec![(700, TerminateMode::Force)]);
        assert_eq!(primitives.deleted(), vec!["/home/alice/report.odt"]);
        let JobResult::Deleted(report) = result else {
            panic!("a delete report expected");
        };
        assert_eq!((report.items, report.bytes), (3, 4096));
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, ActionErrorCode::InUse);
        assert!(report.failures[0]
            .message
            .starts_with("1 deleted file is still open"));
        assert!(report.failures[0].message.ends_with(STILL_OPEN_NOTE));
    }

    #[tokio::test]
    async fn delete_at_restart_is_unsupported() {
        let primitives = Arc::new(FakePrimitives::default());
        let mut request = force(vec![], vec![]);
        request.fallback = ForceDeleteFallback::DeleteAtRestart;
        let failure = run(&primitives, &FakeSystemd::default(), request)
            .await
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Unsupported);
    }

    #[tokio::test]
    async fn a_protected_holder_is_not_ended() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_process(FakeProcess::new(2, "uplink-agent"));
        primitives.add_holder(holder(2, 100, &["/home/alice/report.odt"], &[]));
        let failure = run(
            &primitives,
            &FakeSystemd::default(),
            force(vec![target(2, 100)], vec![]),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Protected);
        assert!(primitives.signalled().is_empty());
    }

    #[tokio::test]
    async fn per_path_refusals_do_not_hide_the_rest() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.set_delete_result(1, 10);
        primitives.refuse_path("/home/alice/locked");
        let report = delete_paths(
            primitives.clone(),
            vec!["/home/alice/locked".into(), "/home/alice/free".into()],
            guard(true),
            ProgressSink::discard(),
            &CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(report.items, 1);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].path, "/home/alice/locked");
    }

    #[tokio::test]
    async fn holders_carry_the_policy() {
        let primitives = Arc::new(FakePrimitives::default());
        primitives.add_holder(holder(1, 1, &["/home/alice/a"], &[]));
        primitives.add_holder(holder(9, 1, &["/home/alice/a"], &[]));
        primitives.add_holder(holder(70, 1, &["/home/alice/a"], &["x.service"]));
        let JobResult::LockHolders(report) = find_holders(
            primitives,
            context(),
            Some(9),
            guard(false),
            LockHolderQuery {
                paths: vec!["/home/alice/a".into()],
            },
            &CancelToken::new(),
        )
        .await
        .unwrap() else {
            panic!("holders expected");
        };
        use uplink_proto::actions::HolderPolicy;
        assert!(matches!(
            report.holders[0].policy,
            HolderPolicy::Denied { .. }
        ));
        assert!(matches!(
            report.holders[1].policy,
            HolderPolicy::Warn { .. }
        ));
        assert_eq!(report.holders[2].policy, HolderPolicy::Allowed);
        assert_eq!(report.holders[2].services, vec!["x.service"]);
    }
}
