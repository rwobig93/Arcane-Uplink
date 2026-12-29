//! Permanent delete, lock holders and force delete. The OS work sits behind
//! [`FileOps`] and [`HolderSource`] so the force delete rules (holder
//! re-verification, what is scheduled for restart) are testable without
//! touching real files or processes.

use std::sync::atomic::{AtomicBool, Ordering};

use uplink_core::entity_policy::{ProcessFacts, ServiceOp, Verdict};
use uplink_osops::delete::{
    schedule_at_restart, DeleteProgress, DeleteReport as OsDeleteReport, Deleter, RestartReport,
};
use uplink_osops::holders::{Holder, HolderKind as OsHolderKind, HolderQuery, HolderReport};
use uplink_osops::path::{EntryKind, LocalPath, SafeRoot};
use uplink_osops::start_time::ObservedStart;
use uplink_osops::{ErrorCode, StartTime};
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, DeleteReport, ForceDelete, ForceDeleteFallback, HolderKind,
    HolderPolicy, JobProgress, JobResult, LockHolder, LockHolderReport, PathFailure, ProcessStart,
    ProcessTarget, MAX_FAILURES,
};

use super::errors::{action_code, path_failure, restart_failure, NETWORK_DRIVE};
use super::process::{start_time, ProcessEnder};
use super::service::ServiceController;
use super::stopped;
use crate::actions::executor::ProgressSink;
use crate::actions::policy::TargetGuard;

/// What `GetDriveTypeW` says about a path's drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriveKind {
    Local,
    Network,
    /// Not visible to the service: a drive letter mapped in a user's own
    /// sign-in session, or a drive that is gone.
    Missing,
}

/// Checks a resolved target before it is touched; the policy re-check.
pub(crate) type Verify<'v> = &'v dyn Fn(&LocalPath) -> Result<(), ActionFailure>;

/// The file system calls the executor needs.
pub(crate) trait FileOps: Send + Sync {
    fn drive(&self, path: &LocalPath) -> DriveKind;
    /// Opens `path` without following links, runs `verify` on the verified
    /// path, then deletes it permanently.
    fn delete(
        &self,
        path: &LocalPath,
        verify: Verify<'_>,
        cancel: &AtomicBool,
        progress: &dyn Fn(DeleteProgress),
    ) -> Result<OsDeleteReport, ActionFailure>;
    /// Like `delete`, but registers what is left for removal at restart.
    fn schedule(
        &self,
        path: &LocalPath,
        verify: Verify<'_>,
        cancel: &AtomicBool,
    ) -> Result<RestartReport, ActionFailure>;
}

pub(crate) trait HolderSource: Send + Sync {
    fn find(&self, paths: &[LocalPath], cancel: &AtomicBool) -> HolderReport;
}

/// The live implementations over `uplink_osops`.
pub(crate) struct OsFiles;

impl OsFiles {
    fn open(path: &LocalPath, verify: Verify<'_>) -> Result<SafeRoot, ActionFailure> {
        let root = SafeRoot::open(path).map_err(|error| path_failure(&error))?;
        verify(root.path())?;
        Ok(root)
    }
}

impl FileOps for OsFiles {
    fn drive(&self, path: &LocalPath) -> DriveKind {
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;
        const DRIVE_NO_ROOT_DIR: u32 = 1;
        const DRIVE_REMOTE: u32 = 4;
        let Some(drive) = path.normal().drive() else {
            return DriveKind::Missing;
        };
        let root: Vec<u16> = format!("{drive}:\\")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: a NUL-terminated string that outlives the call.
        match unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) } {
            DRIVE_REMOTE => DriveKind::Network,
            DRIVE_NO_ROOT_DIR => DriveKind::Missing,
            _ => DriveKind::Local,
        }
    }

    fn delete(
        &self,
        path: &LocalPath,
        verify: Verify<'_>,
        cancel: &AtomicBool,
        progress: &dyn Fn(DeleteProgress),
    ) -> Result<OsDeleteReport, ActionFailure> {
        let root = Self::open(path, verify)?;
        Ok(Deleter::new(cancel, progress).remove(&root))
    }

    fn schedule(
        &self,
        path: &LocalPath,
        verify: Verify<'_>,
        cancel: &AtomicBool,
    ) -> Result<RestartReport, ActionFailure> {
        let root = Self::open(path, verify)?;
        schedule_at_restart(&root, cancel).map_err(|error| restart_failure(&error))
    }
}

pub(crate) struct OsHolders;

impl HolderSource for OsHolders {
    fn find(&self, paths: &[LocalPath], cancel: &AtomicBool) -> HolderReport {
        HolderQuery::new(paths).find(cancel)
    }
}

/// Whether a measured or inspected path may be opened from the service.
pub(crate) fn check_drive(files: &dyn FileOps, path: &LocalPath) -> Result<(), ActionFailure> {
    match files.drive(path) {
        DriveKind::Local => Ok(()),
        DriveKind::Network => Err(ActionFailure::new(
            ActionErrorCode::Unsupported,
            NETWORK_DRIVE,
        )),
        DriveKind::Missing => Err(ActionFailure::new(
            ActionErrorCode::Unsupported,
            format!(
                "The Arcane Uplink service can't see drive {}. {NETWORK_DRIVE}",
                path.normal().drive().map(String::from).unwrap_or_default()
            ),
        )),
    }
}

pub(crate) fn parse_path(path: &str) -> Result<LocalPath, ActionFailure> {
    LocalPath::parse(path).map_err(|error| path_failure(&error))
}

/// Deleted totals across the paths of one job.
#[derive(Debug, Default)]
struct DeleteTally {
    items: u64,
    bytes: u64,
    failures: Vec<PathFailure>,
    /// Each deleted root with what deleting it left behind.
    leftovers: Vec<(LocalPath, OsDeleteReport)>,
}

impl DeleteTally {
    fn fail(&mut self, path: &str, failure: ActionFailure) {
        if self.failures.len() < MAX_FAILURES {
            self.failures.push(PathFailure {
                path: path.to_string(),
                code: failure.code,
                message: failure.message,
            });
        }
    }

    fn add(&mut self, path: LocalPath, report: OsDeleteReport) {
        self.items += report.items;
        self.bytes += report.bytes;
        for failure in &report.failures.items {
            self.fail(
                &failure.path,
                ActionFailure::new(action_code(failure.code), failure.message.clone()),
            );
        }
        if report.failures.truncated() {
            let hidden = report.failures.total - report.failures.items.len() as u64;
            self.fail(
                path.as_str(),
                ActionFailure::new(
                    ActionErrorCode::InUse,
                    format!("{hidden} more items inside could not be deleted."),
                ),
            );
        }
        self.leftovers.push((path, report));
    }

    /// Nothing deleted and something failed fails the job; anything deleted
    /// succeeds with the failures listed.
    fn into_result(self, paths: usize) -> Result<JobResult, ActionFailure> {
        if self.items == 0 && !self.failures.is_empty() {
            let first = &self.failures[0];
            let message = if paths == 1 && self.failures.len() == 1 {
                first.message.clone()
            } else {
                "Nothing was deleted. See the list for why.".to_string()
            };
            return Err(ActionFailure {
                failures: self.failures.clone(),
                ..ActionFailure::new(first.code, message)
            });
        }
        Ok(JobResult::Deleted(DeleteReport {
            items: self.items,
            bytes: self.bytes,
            failures: self.failures,
        }))
    }
}

/// What to register for removal at restart after a delete left `report`
/// behind under `root`: only what failed because it was in use. When every
/// failure under the root is in use (or already gone) the root itself is
/// registered, so its folders go too; otherwise only the in-use items.
pub(crate) fn restart_targets(root: &str, report: &OsDeleteReport) -> Vec<String> {
    let failures = &report.failures.items;
    let in_use: Vec<String> = failures
        .iter()
        .filter(|failure| failure.code == ErrorCode::InUse)
        .map(|failure| failure.path.clone())
        .collect();
    if in_use.is_empty() {
        return Vec::new();
    }
    let only_in_use = failures
        .iter()
        .all(|failure| matches!(failure.code, ErrorCode::InUse | ErrorCode::NotFound));
    if only_in_use {
        vec![root.to_string()]
    } else {
        in_use
    }
}

/// Whether a holder's start time names the process the caller chose.
pub(crate) fn same_start(holder: StartTime, chosen: StartTime) -> bool {
    match holder {
        StartTime::NativeTicks(ticks) => ObservedStart::from_filetime(ticks).matches(chosen),
        StartTime::EpochSeconds(_) => holder == chosen,
    }
}

/// Every process to end must still hold one of the files, and every service
/// to stop must run in a holder: the agent never ends what the client
/// merely named.
pub(crate) fn verify_choices(
    report: &HolderReport,
    terminate: &[ProcessTarget],
    stop_services: &[String],
) -> Result<(), ActionFailure> {
    for target in terminate {
        let still_holds = report.holders.iter().any(|holder| {
            holder.pid == target.pid && same_start(holder.start, start_time(target.start))
        });
        if !still_holds {
            return Err(ActionFailure::new(
                ActionErrorCode::TargetChanged,
                format!(
                    "{} is no longer using these items. Look again for what is using them.",
                    display_name(&target.name, target.pid)
                ),
            ));
        }
    }
    for name in stop_services {
        let hosted = report.holders.iter().any(|holder| {
            holder
                .services
                .iter()
                .any(|service| service.eq_ignore_ascii_case(name))
        });
        if !hosted {
            return Err(ActionFailure::new(
                ActionErrorCode::TargetChanged,
                format!(
                    "The service {name} is not using these items. Look again for what is using them."
                ),
            ));
        }
    }
    Ok(())
}

fn display_name(name: &str, pid: u32) -> String {
    if name.is_empty() {
        format!("Process {pid}")
    } else {
        name.to_string()
    }
}

/// File actions for one job.
pub(crate) struct FileActions<'a> {
    pub files: &'a dyn FileOps,
    pub holders: &'a dyn HolderSource,
    pub processes: ProcessEnder<'a>,
    pub guard: &'a TargetGuard,
    pub cancel: &'a AtomicBool,
    pub progress: &'a ProgressSink,
}

impl FileActions<'_> {
    fn check_cancel(&self) -> Result<(), ActionFailure> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(stopped())
        } else {
            Ok(())
        }
    }

    fn verify_delete(&self) -> impl Fn(&LocalPath) -> Result<(), ActionFailure> + '_ {
        move |path: &LocalPath| self.guard.check_path(path.as_str())
    }

    /// `DeletePaths`.
    pub(crate) fn delete(&self, paths: &[String]) -> Result<JobResult, ActionFailure> {
        self.delete_all(paths)?.into_result(paths.len())
    }

    fn delete_all(&self, paths: &[String]) -> Result<DeleteTally, ActionFailure> {
        let mut tally = DeleteTally::default();
        let verify = self.verify_delete();
        for (index, raw) in paths.iter().enumerate() {
            self.check_cancel()?;
            let path = match parse_path(raw).and_then(|path| {
                check_drive(self.files, &path)?;
                Ok(path)
            }) {
                Ok(path) => path,
                Err(failure) => {
                    tally.fail(raw, failure);
                    continue;
                }
            };
            let (items, bytes) = (tally.items, tally.bytes);
            let progress = |step: DeleteProgress| {
                self.progress.report(JobProgress {
                    items_done: items + step.items,
                    items_total: None,
                    bytes_done: bytes + step.bytes,
                    current: step.current.or_else(|| Some(raw.clone())),
                });
            };
            match self.files.delete(&path, &verify, self.cancel, &progress) {
                Ok(report) => {
                    let cancelled = report.cancelled;
                    tally.add(path, report);
                    if cancelled {
                        // Steps are reported now and then, so the last ones
                        // may be missing from the count.
                        self.progress.report(JobProgress {
                            items_done: tally.items,
                            bytes_done: tally.bytes,
                            ..JobProgress::default()
                        });
                        return Err(stopped());
                    }
                }
                Err(failure) => tally.fail(raw, failure),
            }
            self.progress.report(JobProgress {
                items_done: tally.items,
                items_total: None,
                bytes_done: tally.bytes,
                current: paths.get(index + 1).cloned(),
            });
        }
        Ok(tally)
    }

    /// `FindLockHolders`.
    pub(crate) fn find_holders(&self, paths: &[String]) -> Result<JobResult, ActionFailure> {
        let paths = paths
            .iter()
            .map(|path| parse_path(path))
            .collect::<Result<Vec<_>, _>>()?;
        let report = self.holders.find(&paths, self.cancel);
        self.check_cancel()?;
        Ok(JobResult::LockHolders(LockHolderReport {
            holders: report
                .holders
                .iter()
                .map(|holder| self.lock_holder(holder))
                .collect(),
            limits: report.limit_messages(),
            truncated: report.truncated,
        }))
    }

    fn lock_holder(&self, holder: &Holder) -> LockHolder {
        let facts = self
            .processes
            .api
            .open(holder.pid, holder.start)
            .map(|process| self.processes.facts_of(process.as_ref()))
            .unwrap_or_else(|_| ProcessFacts {
                pid: holder.pid,
                name: holder.name.clone(),
                exe_path: holder.exe_path.clone(),
                is_critical_flag: holder.critical.then_some(true),
                is_self_agent: holder.pid == std::process::id(),
                is_self_app: self.processes.caller_pid == Some(holder.pid),
                ..ProcessFacts::default()
            });
        let policy = match self.guard.process_verdict(&facts) {
            Verdict::Allowed => HolderPolicy::Allowed,
            Verdict::Warn { reason } => HolderPolicy::Warn { reason },
            Verdict::Denied { reason } => HolderPolicy::Denied { reason },
        };
        LockHolder {
            process: ProcessTarget {
                pid: holder.pid,
                start: match holder.start {
                    StartTime::EpochSeconds(seconds) => ProcessStart::EpochSeconds(seconds),
                    StartTime::NativeTicks(ticks) => ProcessStart::NativeTicks(ticks),
                },
                name: holder.name.clone(),
                exe_path: holder.exe_path.clone(),
            },
            user: holder.user.clone(),
            services: holder.services.clone(),
            kind: match holder.kind {
                OsHolderKind::OpenFile => HolderKind::OpenFile,
                OsHolderKind::MappedImage => HolderKind::MappedImage,
                OsHolderKind::WorkingDirectory => HolderKind::WorkingDirectory,
                OsHolderKind::Other => HolderKind::Other,
            },
            paths: holder.paths.clone(),
            policy,
        }
    }

    /// `ForceDelete`: re-find the holders, check every choice against them
    /// and the policy before ending anything, stop the chosen services, end
    /// the chosen processes, delete, then deal with what is still in use.
    pub(crate) fn force_delete(
        &self,
        request: &ForceDelete,
        services: &mut ServiceController<'_>,
    ) -> Result<JobResult, ActionFailure> {
        let paths = request
            .paths
            .iter()
            .map(|path| {
                let path = parse_path(path)?;
                check_drive(self.files, &path)?;
                Ok(path)
            })
            .collect::<Result<Vec<_>, ActionFailure>>()?;
        if !request.terminate.is_empty() || !request.stop_services.is_empty() {
            let report = self.holders.find(&paths, self.cancel);
            self.check_cancel()?;
            verify_choices(&report, &request.terminate, &request.stop_services)?;
        }
        for name in &request.stop_services {
            self.guard.check_service(name, ServiceOp::Stop)?;
        }
        let cleared = request
            .terminate
            .iter()
            .map(|target| {
                self.processes
                    .clear(target)
                    .map(|cleared| (target.pid, cleared))
            })
            .collect::<Result<Vec<_>, _>>()?;

        for name in &request.stop_services {
            self.check_cancel()?;
            services.stop_for_holder(name)?;
        }
        for (pid, process) in &cleared {
            self.check_cancel()?;
            self.processes.end(process, *pid)?;
        }

        let tally = self.delete_all(&request.paths)?;
        if request.fallback != ForceDeleteFallback::DeleteAtRestart {
            return tally.into_result(request.paths.len());
        }
        self.schedule_leftovers(tally, request.paths.len())
    }

    /// Registers what is still in use for removal at restart. The result
    /// counts what will be removed then, never as deleted.
    fn schedule_leftovers(
        &self,
        tally: DeleteTally,
        paths: usize,
    ) -> Result<JobResult, ActionFailure> {
        let targets: Vec<String> = tally
            .leftovers
            .iter()
            .flat_map(|(root, report)| restart_targets(root.as_str(), report))
            .collect();
        if targets.is_empty() {
            return tally.into_result(paths);
        }
        let mut failures: Vec<PathFailure> = tally
            .failures
            .iter()
            .filter(|failure| {
                failure.code != ActionErrorCode::InUse
                    || !targets.iter().any(|target| {
                        uplink_osops::holders::prefix_match(&failure.path, target, true)
                    })
            })
            .cloned()
            .collect();
        let verify = self.verify_delete();
        let mut scheduled = 0u64;
        for target in &targets {
            self.check_cancel()?;
            let outcome = parse_path(target)
                .and_then(|path| self.files.schedule(&path, &verify, self.cancel));
            match outcome {
                Ok(report) => {
                    scheduled += report.scheduled;
                    for failure in report.failures.items {
                        push_capped(
                            &mut failures,
                            PathFailure {
                                path: failure.path,
                                code: action_code(failure.code),
                                message: failure.message,
                            },
                        );
                    }
                }
                Err(failure) => push_capped(
                    &mut failures,
                    PathFailure {
                        path: target.clone(),
                        code: failure.code,
                        message: failure.message,
                    },
                ),
            }
        }
        if scheduled == 0 {
            return DeleteTally { failures, ..tally }.into_result(paths);
        }
        Ok(JobResult::ScheduledAtRestart(DeleteReport {
            items: scheduled,
            bytes: tally.bytes,
            failures,
        }))
    }
}

fn push_capped(failures: &mut Vec<PathFailure>, failure: PathFailure) {
    if failures.len() < MAX_FAILURES {
        failures.push(failure);
    }
}

/// Measuring needs a folder reached without following links.
pub(crate) fn measurable_root(files: &dyn FileOps, raw: &str) -> Result<LocalPath, ActionFailure> {
    let path = parse_path(raw)?;
    check_drive(files, &path)?;
    if path.segments().is_empty() {
        // A drive root cannot be reached through a link.
        return Ok(path);
    }
    let root = SafeRoot::open(&path).map_err(|error| path_failure(&error))?;
    match root.kind() {
        EntryKind::Directory => Ok(path),
        EntryKind::File => Err(ActionFailure::new(
            ActionErrorCode::NotFound,
            "Choose a folder to measure.",
        )),
        EntryKind::Link => Err(ActionFailure::new(
            ActionErrorCode::Unsupported,
            "This is a link or junction. Measure the folder it points to instead.",
        )),
    }
}
