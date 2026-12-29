//! Executor rules with fake OS seams, plus live checks that touch only this
//! test's own child process and scratch folders under `<repo>/temp/`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use uplink_core::entity_policy::{OsFlavor, PathEnv, ProcessFacts};
use uplink_osops::delete::{DeleteProgress, DeleteReport as OsDeleteReport, RestartReport};
use uplink_osops::holders::{Holder, HolderKind as OsHolderKind, HolderLimit, HolderReport};
use uplink_osops::path::LocalPath;
use uplink_osops::process::ProcessError;
use uplink_osops::scan::CancelToken as ScanCancel;
use uplink_osops::{ErrorCode, FailureList, PathFailure as OsPathFailure, StartTime};
use uplink_proto::actions::{
    ActCommand, ActionErrorCode, ActionFailure, DeletePaths, ForceDelete, ForceDeleteFallback,
    HolderPolicy, JobProgress, JobResult, KillMode, KillProcess, LockHolderQuery, MeasureTree,
    ProcessStart, ProcessTarget, ServiceControl, ServiceVerb,
};

use super::errors::{ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_SERVICE_DISABLED};
use super::files::{restart_targets, DriveKind, FileOps, HolderSource, Verify};
use super::process::{LiveProcess, ProcessApi};
use super::service::{RunState, ScmApi, ServiceConfig, ServiceStatus, WaitPolicy};
use super::{Parts, WindowsEntityExecutor};
use crate::actions::executor::{
    Account, CallerIdentity, EntityExecutor, ExecRequest, ProgressSink,
};
use crate::actions::policy::{ActionPolicy, TargetGuard};

type Log = Arc<Mutex<Vec<String>>>;

fn guard(acknowledged: bool) -> TargetGuard {
    // The scratch folders live in the repo, which may sit inside the signed-in
    // user's profile; that profile is the requester's own so they need no
    // acknowledgement.
    let profile = std::env::var("USERPROFILE")
        .ok()
        .filter(|value| !value.is_empty());
    TargetGuard::new(
        ActionPolicy::new(PathEnv::windows(r"C:\Windows"), OsFlavor::Windows)
            .with_current_profile(profile),
        acknowledged,
    )
}

fn caller() -> CallerIdentity {
    CallerIdentity {
        account: Account::Sid("S-1-5-21-1-2-3-1001".into()),
        pid: Some(1),
        start_time: None,
        elevated: true,
        system: false,
    }
}

fn request(command: ActCommand) -> ExecRequest {
    let acknowledged = command.acknowledged_warning();
    ExecRequest {
        command,
        caller: caller(),
        guard: guard(acknowledged),
    }
}

// ---- Fake service manager ----

#[derive(Clone)]
struct FakeService {
    state: RunState,
    accepts_stop: bool,
    disabled: bool,
    /// Services that depend on this one, in stop order.
    dependents: Vec<String>,
    /// A stop leaves it stop-pending forever.
    hangs_on_stop: bool,
}

impl FakeService {
    fn running() -> Self {
        Self {
            state: RunState::Running,
            accepts_stop: true,
            disabled: false,
            dependents: Vec::new(),
            hangs_on_stop: false,
        }
    }

    fn stopped() -> Self {
        Self {
            state: RunState::Stopped,
            ..Self::running()
        }
    }
}

struct FakeScm {
    services: Mutex<HashMap<String, FakeService>>,
    hosted: HashMap<u32, Vec<String>>,
    log: Log,
}

impl FakeScm {
    fn new(log: &Log, services: &[(&str, FakeService)]) -> Self {
        Self {
            services: Mutex::new(
                services
                    .iter()
                    .map(|(name, service)| (name.to_string(), service.clone()))
                    .collect(),
            ),
            hosted: HashMap::new(),
            log: Arc::clone(log),
        }
    }

    fn with_hosted(mut self, pid: u32, names: &[&str]) -> Self {
        self.hosted
            .insert(pid, names.iter().map(|n| n.to_string()).collect());
        self
    }
}

const NO_SUCH_SERVICE: u32 = 1060;

impl ScmApi for FakeScm {
    fn status(&self, name: &str) -> Result<ServiceStatus, u32> {
        let services = self.services.lock();
        let service = services.get(name).ok_or(NO_SUCH_SERVICE)?;
        Ok(ServiceStatus {
            state: service.state,
            accepts_stop: service.accepts_stop,
            wait_hint: Duration::from_millis(10),
        })
    }

    fn config(&self, name: &str) -> Result<ServiceConfig, u32> {
        let services = self.services.lock();
        let service = services.get(name).ok_or(NO_SUCH_SERVICE)?;
        Ok(ServiceConfig {
            display_name: Some(format!("{name} display")),
            disabled: service.disabled,
        })
    }

    fn active_dependents(&self, name: &str) -> Result<Vec<String>, u32> {
        let services = self.services.lock();
        let service = services.get(name).ok_or(NO_SUCH_SERVICE)?;
        Ok(service
            .dependents
            .iter()
            .filter(|dep| services.get(*dep).is_some_and(|d| d.state.is_active()))
            .cloned()
            .collect())
    }

    fn stop(&self, name: &str) -> Result<(), u32> {
        let running_dependents = !self.active_dependents(name)?.is_empty();
        let mut services = self.services.lock();
        let service = services.get_mut(name).ok_or(NO_SUCH_SERVICE)?;
        if running_dependents {
            return Err(ERROR_DEPENDENT_SERVICES_RUNNING);
        }
        self.log.lock().push(format!("stop {name}"));
        service.state = if service.hangs_on_stop {
            RunState::StopPending
        } else {
            RunState::Stopped
        };
        Ok(())
    }

    fn start(&self, name: &str) -> Result<(), u32> {
        let mut services = self.services.lock();
        let service = services.get_mut(name).ok_or(NO_SUCH_SERVICE)?;
        if service.disabled {
            return Err(ERROR_SERVICE_DISABLED);
        }
        self.log.lock().push(format!("start {name}"));
        service.state = RunState::Running;
        Ok(())
    }

    fn hosted_by(&self, pid: u32) -> Result<Vec<String>, u32> {
        Ok(self.hosted.get(&pid).cloned().unwrap_or_default())
    }
}

// ---- Fake processes ----

const TICKS: u64 = 133_485_408_000_000_000;

#[derive(Clone)]
struct FakeProcessInfo {
    ticks: u64,
    facts: ProcessFacts,
}

struct FakeProcesses {
    processes: HashMap<u32, FakeProcessInfo>,
    log: Log,
}

impl FakeProcesses {
    fn new(log: &Log) -> Self {
        Self {
            processes: HashMap::new(),
            log: Arc::clone(log),
        }
    }

    fn with(mut self, pid: u32, name: &str, exe: &str) -> Self {
        self.processes.insert(
            pid,
            FakeProcessInfo {
                ticks: TICKS + u64::from(pid),
                facts: ProcessFacts {
                    pid,
                    name: name.into(),
                    exe_path: Some(exe.into()),
                    is_critical_flag: Some(false),
                    ..ProcessFacts::default()
                },
            },
        );
        self
    }

    fn critical(mut self, pid: u32) -> Self {
        if let Some(info) = self.processes.get_mut(&pid) {
            info.facts.is_critical_flag = Some(true);
        }
        self
    }
}

struct FakeProcess {
    info: FakeProcessInfo,
    log: Log,
}

impl LiveProcess for FakeProcess {
    fn facts(&self) -> ProcessFacts {
        self.info.facts.clone()
    }

    fn terminate(&self, _timeout: Duration) -> Result<(), ProcessError> {
        self.log.lock().push(format!("end {}", self.info.facts.pid));
        Ok(())
    }
}

impl ProcessApi for FakeProcesses {
    fn open(&self, pid: u32, start: StartTime) -> Result<Box<dyn LiveProcess>, ProcessError> {
        let info = self.processes.get(&pid).ok_or(ProcessError::NotFound)?;
        if start != StartTime::NativeTicks(info.ticks) {
            return Err(ProcessError::TargetChanged);
        }
        Ok(Box::new(FakeProcess {
            info: info.clone(),
            log: Arc::clone(&self.log),
        }))
    }
}

fn target(pid: u32, name: &str) -> ProcessTarget {
    ProcessTarget {
        pid,
        start: ProcessStart::NativeTicks(TICKS + u64::from(pid)),
        name: name.into(),
        exe_path: None,
    }
}

// ---- Fake files and holders ----

struct FakeFiles {
    /// What deleting each path leaves behind; absent paths delete cleanly.
    outcomes: HashMap<String, Vec<(String, ErrorCode)>>,
    /// Every delete stops halfway, as after a cancel.
    stops: bool,
    log: Log,
}

impl FakeFiles {
    fn new(log: &Log) -> Self {
        Self {
            outcomes: HashMap::new(),
            stops: false,
            log: Arc::clone(log),
        }
    }

    fn stopping(log: &Log) -> Self {
        Self {
            stops: true,
            ..Self::new(log)
        }
    }

    fn leaving(mut self, root: &str, failures: &[(&str, ErrorCode)]) -> Self {
        self.outcomes.insert(
            root.into(),
            failures
                .iter()
                .map(|(path, code)| (path.to_string(), *code))
                .collect(),
        );
        self
    }
}

impl FileOps for FakeFiles {
    fn drive(&self, path: &LocalPath) -> DriveKind {
        match path.normal().drive() {
            Some('Z') => DriveKind::Network,
            Some('Y') => DriveKind::Missing,
            _ => DriveKind::Local,
        }
    }

    fn delete(
        &self,
        path: &LocalPath,
        verify: Verify<'_>,
        _cancel: &AtomicBool,
        _progress: &dyn Fn(DeleteProgress),
    ) -> Result<OsDeleteReport, ActionFailure> {
        verify(path)?;
        self.log.lock().push(format!("delete {path}"));
        let mut failures = FailureList::default();
        for (failed, code) in self.outcomes.get(path.as_str()).into_iter().flatten() {
            failures.push(OsPathFailure {
                path: failed.clone(),
                code: *code,
                message: "Held.".into(),
            });
        }
        Ok(OsDeleteReport {
            items: 3,
            bytes: 300,
            failures,
            cancelled: self.stops,
        })
    }

    fn schedule(
        &self,
        path: &LocalPath,
        verify: Verify<'_>,
        _cancel: &AtomicBool,
    ) -> Result<RestartReport, ActionFailure> {
        verify(path)?;
        self.log.lock().push(format!("schedule {path}"));
        Ok(RestartReport {
            scheduled: 2,
            ..RestartReport::default()
        })
    }
}

struct FakeHolders {
    report: HolderReport,
    log: Log,
}

impl HolderSource for FakeHolders {
    fn find(&self, _paths: &[LocalPath], _cancel: &AtomicBool) -> HolderReport {
        self.log.lock().push("find holders".into());
        self.report.clone()
    }
}

fn holder(pid: u32, name: &str, services: &[&str]) -> Holder {
    Holder {
        pid,
        start: StartTime::NativeTicks(TICKS + u64::from(pid)),
        name: name.into(),
        exe_path: Some(format!(r"C:\Apps\{name}")),
        user: None,
        services: services.iter().map(|s| s.to_string()).collect(),
        kind: OsHolderKind::OpenFile,
        paths: vec![r"D:\scratch\a.txt".into()],
        critical: false,
    }
}

struct Harness {
    log: Log,
    parts: Parts,
}

impl Harness {
    fn new(
        scm: impl FnOnce(&Log) -> FakeScm,
        processes: impl FnOnce(&Log) -> FakeProcesses,
        files: impl FnOnce(&Log) -> FakeFiles,
        holders: Vec<Holder>,
    ) -> Self {
        let log: Log = Arc::default();
        let parts = Parts {
            scm: Box::new(scm(&log)),
            processes: Box::new(processes(&log)),
            files: Box::new(files(&log)),
            holders: Box::new(FakeHolders {
                report: HolderReport {
                    holders,
                    limits: vec![HolderLimit::FolderBrowsingNotDetected],
                    ..HolderReport::default()
                },
                log: Arc::clone(&log),
            }),
            wait: WaitPolicy {
                cap: Duration::from_millis(60),
                min_poll: Duration::from_millis(5),
                max_poll: Duration::from_millis(10),
            },
        };
        Self { log, parts }
    }

    fn services(services: &[(&str, FakeService)]) -> Self {
        let services: Vec<(String, FakeService)> = services
            .iter()
            .map(|(n, s)| (n.to_string(), s.clone()))
            .collect();
        Self::new(
            move |log| {
                let named: Vec<(&str, FakeService)> = services
                    .iter()
                    .map(|(n, s)| (n.as_str(), s.clone()))
                    .collect();
                FakeScm::new(log, &named)
            },
            FakeProcesses::new,
            FakeFiles::new,
            Vec::new(),
        )
    }

    fn run(&self, command: ActCommand) -> Result<JobResult, ActionFailure> {
        self.parts.run(
            &request(command),
            &ProgressSink::discard(),
            &ScanCancel::new(),
        )
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().clone()
    }
}

fn control(name: &str, verb: ServiceVerb, include_dependents: bool) -> ActCommand {
    ActCommand::ControlService(ServiceControl {
        name: name.into(),
        verb,
        include_dependents,
        acknowledge_warning: false,
    })
}

fn main_with(dependents: &[&str]) -> FakeService {
    FakeService {
        dependents: dependents.iter().map(|d| d.to_string()).collect(),
        ..FakeService::running()
    }
}

// ---- Services ----

#[test]
fn running_dependents_block_a_stop_unless_included() {
    let harness = Harness::services(&[
        ("FakeMain", main_with(&["FakeDepB", "FakeDepA"])),
        ("FakeDepA", FakeService::running()),
        ("FakeDepB", FakeService::running()),
    ]);
    let failure = harness
        .run(control("FakeMain", ServiceVerb::Stop, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::DependentsRunning);
    assert_eq!(failure.dependents, ["FakeDepB", "FakeDepA"]);
    assert!(failure.message.contains("FakeDepB, FakeDepA"));
    assert!(harness.log().is_empty(), "nothing was stopped");

    let result = harness
        .run(control("FakeMain", ServiceVerb::Stop, true))
        .unwrap();
    assert_eq!(
        harness.log(),
        ["stop FakeDepB", "stop FakeDepA", "stop FakeMain"]
    );
    let JobResult::ServiceStates(states) = result else {
        panic!("{result:?}")
    };
    let names: Vec<_> = states.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["FakeDepB", "FakeDepA", "FakeMain"]);
    assert!(states.iter().all(|s| !s.active));
    assert_eq!(states[2].display_name.as_deref(), Some("FakeMain display"));
}

#[test]
fn restart_brings_back_only_the_dependents_that_were_running() {
    let harness = Harness::services(&[
        ("FakeMain", main_with(&["FakeRunning", "FakeIdle"])),
        ("FakeRunning", FakeService::running()),
        ("FakeIdle", FakeService::stopped()),
    ]);
    let result = harness
        .run(control("FakeMain", ServiceVerb::Restart, true))
        .unwrap();
    assert_eq!(
        harness.log(),
        [
            "stop FakeRunning",
            "stop FakeMain",
            "start FakeMain",
            "start FakeRunning"
        ]
    );
    let JobResult::ServiceStates(states) = result else {
        panic!("{result:?}")
    };
    assert!(states.iter().all(|s| s.active && s.name != "FakeIdle"));
}

#[test]
fn a_pending_state_past_the_cap_times_out() {
    let harness = Harness::services(&[(
        "FakeSlow",
        FakeService {
            hangs_on_stop: true,
            ..FakeService::running()
        },
    )]);
    let failure = harness
        .run(control("FakeSlow", ServiceVerb::Stop, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Timeout);
    assert!(failure.message.contains("FakeSlow"));
}

#[test]
fn a_disabled_service_is_not_started() {
    let harness = Harness::services(&[(
        "FakeOff",
        FakeService {
            disabled: true,
            ..FakeService::stopped()
        },
    )]);
    let failure = harness
        .run(control("FakeOff", ServiceVerb::Start, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Disabled);
    assert!(failure
        .message
        .contains("Turn the service on in Services first"));
    assert!(harness.log().is_empty());
}

#[test]
fn a_denied_service_or_dependent_is_refused_before_any_control_call() {
    let harness = Harness::services(&[
        ("RpcSs", FakeService::running()),
        ("FakeMain", main_with(&["RpcSs"])),
    ]);
    let failure = harness
        .run(control("RpcSs", ServiceVerb::Stop, true))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Protected);
    let failure = harness
        .run(control("FakeMain", ServiceVerb::Stop, true))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Protected);
    let failure = harness
        .run(control("FakeMain", ServiceVerb::Restart, true))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Protected);
    assert!(harness.log().is_empty());
}

#[test]
fn a_service_that_cannot_stop_says_so() {
    let harness = Harness::services(&[(
        "FakeStuck",
        FakeService {
            accepts_stop: false,
            ..FakeService::running()
        },
    )]);
    let failure = harness
        .run(control("FakeStuck", ServiceVerb::Stop, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::CannotStop);
    assert!(harness.log().is_empty());
}

#[test]
fn a_missing_service_is_not_found() {
    let harness = Harness::services(&[]);
    let failure = harness
        .run(control("FakeGone", ServiceVerb::Start, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::NotFound);
}

// ---- Processes ----

fn kill(target: ProcessTarget, mode: KillMode, acknowledge_warning: bool) -> ActCommand {
    ActCommand::KillProcess(KillProcess {
        target,
        mode,
        acknowledge_warning,
    })
}

fn process_harness(processes: impl FnOnce(&Log) -> FakeProcesses + 'static) -> Harness {
    Harness::new(
        |log| FakeScm::new(log, &[]).with_hosted(30, &["FakeHosted", "FakeOther"]),
        processes,
        FakeFiles::new,
        Vec::new(),
    )
}

#[test]
fn processes_end_only_after_identity_and_policy_checks() {
    let harness = process_harness(|log| {
        FakeProcesses::new(log)
            .with(10, "tool.exe", r"C:\Apps\tool.exe")
            .with(20, "wininit.exe", r"C:\Windows\System32\wininit.exe")
            .critical(20)
            .with(30, "svchost.exe", r"C:\Windows\System32\svchost.exe")
    });

    let failure = harness
        .run(kill(target(10, "tool.exe"), KillMode::Graceful, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Unsupported);

    let mut stale = target(10, "tool.exe");
    stale.start = ProcessStart::NativeTicks(1);
    let failure = harness
        .run(kill(stale, KillMode::Force, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::TargetChanged);

    let failure = harness
        .run(kill(target(20, "wininit.exe"), KillMode::Force, true))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Protected);

    let failure = harness
        .run(kill(target(30, "svchost.exe"), KillMode::Force, false))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::NeedsAcknowledgement);
    assert!(
        failure.message.contains("FakeHosted, FakeOther"),
        "{}",
        failure.message
    );
    assert!(harness.log().is_empty(), "nothing was ended");

    assert_eq!(
        harness
            .run(kill(target(10, "tool.exe"), KillMode::Force, false))
            .unwrap(),
        JobResult::Done
    );
    assert_eq!(harness.log(), ["end 10"]);
}

#[test]
fn capabilities_mark_graceful_kill_and_deleted_open_files_unsupported() {
    let caps = WindowsEntityExecutor::new().capabilities();
    assert!(!caps.graceful_kill.is_available());
    assert!(!caps.deleted_open_files.is_available());
    for available in [
        &caps.kill_process,
        &caps.control_service,
        &caps.delete_paths,
        &caps.find_lock_holders,
        &caps.force_delete,
        &caps.delete_at_restart,
        &caps.measure_tree,
    ] {
        assert!(available.is_available());
    }
    let harness = Harness::services(&[]);
    let failure = harness.run(ActCommand::ListDeletedOpenFiles).unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Unsupported);
    assert_eq!(
        Some(failure.message.as_str()),
        caps.deleted_open_files.reason()
    );
}

// ---- Delete, holders and force delete ----

fn delete(paths: &[&str]) -> ActCommand {
    ActCommand::DeletePaths(DeletePaths {
        paths: paths.iter().map(|p| p.to_string()).collect(),
        acknowledge_warning: false,
    })
}

fn force(
    paths: &[&str],
    terminate: Vec<ProcessTarget>,
    stop_services: &[&str],
    fallback: ForceDeleteFallback,
) -> ActCommand {
    ActCommand::ForceDelete(ForceDelete {
        paths: paths.iter().map(|p| p.to_string()).collect(),
        terminate,
        stop_services: stop_services.iter().map(|s| s.to_string()).collect(),
        fallback,
        acknowledge_warning: false,
    })
}

fn files_harness(files: impl FnOnce(&Log) -> FakeFiles + 'static, holders: Vec<Holder>) -> Harness {
    Harness::new(
        |log| FakeScm::new(log, &[("FakeHolderSvc", FakeService::running())]),
        |log| {
            FakeProcesses::new(log)
                .with(10, "editor.exe", r"C:\Apps\editor.exe")
                .with(11, "viewer.exe", r"C:\Apps\viewer.exe")
        },
        files,
        holders,
    )
}

#[test]
fn a_cancelled_delete_reports_everything_it_removed() {
    let harness = files_harness(FakeFiles::stopping, Vec::new());
    let last: Arc<Mutex<Option<JobProgress>>> = Arc::default();
    let seen = Arc::clone(&last);
    let failure = harness
        .parts
        .run(
            &request(delete(&[r"D:\scratch\a"])),
            &ProgressSink::new(move |step| *seen.lock() = Some(step)),
            &ScanCancel::new(),
        )
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Internal);
    assert_eq!(last.lock().as_ref().map(|step| step.items_done), Some(3));
}

#[test]
fn deletes_recheck_the_policy_and_refuse_network_drives() {
    let harness = files_harness(FakeFiles::new, Vec::new());
    let result = harness
        .run(delete(&[
            r"D:\scratch\a",
            r"Z:\share\b",
            r"C:\Windows\System32\drivers",
        ]))
        .unwrap();
    let JobResult::Deleted(report) = result else {
        panic!("{result:?}")
    };
    assert_eq!(report.items, 3);
    assert_eq!(report.failures.len(), 2);
    assert_eq!(report.failures[0].code, ActionErrorCode::Unsupported);
    assert_eq!(report.failures[1].code, ActionErrorCode::Protected);
    assert_eq!(harness.log(), [r"delete D:\scratch\a"]);

    let failure = harness.run(delete(&[r"Y:\mapped\c"])).unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Unsupported);
    assert!(failure.message.contains("network drives"));
}

#[test]
fn lock_holders_carry_the_policy_and_the_lookup_limits() {
    let mut system = holder(40, "csrss.exe", &[]);
    system.critical = true;
    let harness = files_harness(
        FakeFiles::new,
        vec![holder(10, "editor.exe", &["FakeHolderSvc"]), system],
    );
    let result = harness
        .run(ActCommand::FindLockHolders(LockHolderQuery {
            paths: vec![r"D:\scratch\a.txt".into()],
        }))
        .unwrap();
    let JobResult::LockHolders(report) = result else {
        panic!("{result:?}")
    };
    assert_eq!(report.holders.len(), 2);
    assert_eq!(report.holders[0].policy, HolderPolicy::Allowed);
    assert_eq!(report.holders[0].services, ["FakeHolderSvc"]);
    assert_eq!(
        report.holders[0].process.start,
        ProcessStart::NativeTicks(TICKS + 10)
    );
    assert!(matches!(
        report.holders[1].policy,
        HolderPolicy::Denied { .. }
    ));
    assert_eq!(
        report.limits,
        [HolderLimit::FolderBrowsingNotDetected.message()]
    );
}

#[test]
fn force_delete_ends_nothing_the_lookup_no_longer_reports() {
    let harness = files_harness(FakeFiles::new, vec![holder(10, "editor.exe", &[])]);
    let failure = harness
        .run(force(
            &[r"D:\scratch\a.txt"],
            vec![target(10, "editor.exe"), target(11, "viewer.exe")],
            &[],
            ForceDeleteFallback::Report,
        ))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::TargetChanged);
    assert!(failure.message.contains("viewer.exe"));
    assert_eq!(harness.log(), ["find holders"]);

    let mut recycled = target(10, "editor.exe");
    recycled.start = ProcessStart::NativeTicks(TICKS);
    let failure = harness
        .run(force(
            &[r"D:\scratch\a.txt"],
            vec![recycled],
            &[],
            ForceDeleteFallback::Report,
        ))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::TargetChanged);
}

#[test]
fn force_delete_refuses_services_no_holder_runs() {
    let harness = files_harness(FakeFiles::new, vec![holder(10, "editor.exe", &[])]);
    let failure = harness
        .run(force(
            &[r"D:\scratch\a.txt"],
            Vec::new(),
            &["FakeHolderSvc"],
            ForceDeleteFallback::Report,
        ))
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::TargetChanged);
    assert_eq!(harness.log(), ["find holders"]);
}

#[test]
fn force_delete_stops_services_then_ends_holders_then_deletes() {
    let harness = files_harness(
        FakeFiles::new,
        vec![holder(10, "editor.exe", &["FakeHolderSvc"])],
    );
    let result = harness
        .run(force(
            &[r"D:\scratch\a.txt"],
            vec![target(10, "editor.exe")],
            &["FakeHolderSvc"],
            ForceDeleteFallback::Report,
        ))
        .unwrap();
    assert!(matches!(result, JobResult::Deleted(_)), "{result:?}");
    assert_eq!(
        harness.log(),
        [
            "find holders",
            "stop FakeHolderSvc",
            "end 10",
            r"delete D:\scratch\a.txt"
        ]
    );
}

#[test]
fn delete_at_restart_schedules_only_what_was_in_use() {
    let harness = files_harness(
        |log| {
            FakeFiles::new(log)
                .leaving(
                    r"D:\scratch\mixed",
                    &[
                        (r"D:\scratch\mixed\held.dll", ErrorCode::InUse),
                        (r"D:\scratch\mixed\locked.txt", ErrorCode::AccessDenied),
                    ],
                )
                .leaving(
                    r"D:\scratch\busy",
                    &[(r"D:\scratch\busy\x.log", ErrorCode::InUse)],
                )
        },
        Vec::new(),
    );
    let result = harness
        .run(force(
            &[r"D:\scratch\mixed", r"D:\scratch\busy", r"D:\scratch\clean"],
            Vec::new(),
            &[],
            ForceDeleteFallback::DeleteAtRestart,
        ))
        .unwrap();
    let JobResult::ScheduledAtRestart(report) = result else {
        panic!("{result:?}")
    };
    let log = harness.log();
    let scheduled: Vec<_> = log.iter().filter(|e| e.starts_with("schedule")).collect();
    assert_eq!(
        scheduled,
        [
            r"schedule D:\scratch\mixed\held.dll",
            r"schedule D:\scratch\busy"
        ]
    );
    assert_eq!(report.items, 4, "what will go at restart");
    assert_eq!(report.bytes, 900, "space freed now");
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].code, ActionErrorCode::AccessDenied);

    let report = OsDeleteReport::default();
    assert!(restart_targets(r"D:\x", &report).is_empty());
}

#[test]
fn force_delete_with_report_lists_what_stayed() {
    let harness = files_harness(
        |log| {
            FakeFiles::new(log).leaving(
                r"D:\scratch\busy",
                &[(r"D:\scratch\busy\x.log", ErrorCode::InUse)],
            )
        },
        Vec::new(),
    );
    let result = harness
        .run(force(
            &[r"D:\scratch\busy"],
            Vec::new(),
            &[],
            ForceDeleteFallback::Report,
        ))
        .unwrap();
    let JobResult::Deleted(report) = result else {
        panic!("{result:?}")
    };
    assert_eq!(report.failures[0].code, ActionErrorCode::InUse);
    assert!(!harness.log().iter().any(|e| e.starts_with("schedule")));
}

// ---- Live: only this test's own child process and scratch folders ----

fn scratch(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp/agent-actions-tests");
    std::fs::create_dir_all(&base).expect("create scratch base");
    let base = std::fs::canonicalize(&base).expect("canonical scratch base");
    let base = PathBuf::from(
        base.to_string_lossy()
            .strip_prefix(r"\\?\")
            .map(str::to_string)
            .unwrap_or_else(|| base.to_string_lossy().into_owned()),
    );
    let dir = base.join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clear old scratch");
    }
    std::fs::create_dir_all(&dir).expect("create scratch");
    assert!(dir.to_string_lossy().contains("agent-actions-tests"));
    dir
}

fn creation_ticks(child: &std::process::Child) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::GetProcessTimes;
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the child's own live handle and four out parameters.
    unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), created, exited, kernel, user) }
        .expect("process times");
    (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime)
}

async fn run_live(command: ActCommand) -> Result<JobResult, ActionFailure> {
    WindowsEntityExecutor::new()
        .run(
            request(command),
            ProgressSink::discard(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn the_executor_ends_its_own_child_process() {
    let mut child = std::process::Command::new("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn ping");
    let target = ProcessTarget {
        pid: child.id(),
        start: ProcessStart::NativeTicks(creation_ticks(&child)),
        name: "PING.EXE".into(),
        exe_path: None,
    };
    let result = run_live(kill(target, KillMode::Force, false)).await;
    let exited = child.try_wait().expect("wait");
    if exited.is_none() {
        let _ = child.kill();
    }
    assert_eq!(result.unwrap(), JobResult::Done);
    assert!(exited.is_some(), "the child was ended");
}

#[tokio::test]
async fn the_policy_refuses_a_system_folder_without_touching_it() {
    let drivers = r"C:\Windows\System32\drivers";
    let before = std::fs::read_dir(drivers).map(|d| d.count()).ok();
    let failure = run_live(delete(&[drivers])).await.unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Protected);
    assert_eq!(std::fs::read_dir(drivers).map(|d| d.count()).ok(), before);
}

#[tokio::test]
async fn the_executor_deletes_measures_and_finds_holders_in_a_scratch_folder() {
    let dir = scratch("executor");
    let tree = dir.join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    std::fs::write(tree.join("sub").join("a.bin"), vec![1u8; 64 * 1024]).unwrap();
    std::fs::write(tree.join("b.txt"), b"hello").unwrap();
    let tree_path = tree.to_string_lossy().into_owned();

    let result = run_live(ActCommand::MeasureTree(MeasureTree {
        path: tree_path.clone(),
        depth: 2,
        top_files: 5,
    }))
    .await
    .unwrap();
    let JobResult::Measured(measured) = result else {
        panic!("{result:?}")
    };
    assert_eq!(measured.root.files, 2);
    assert!(measured.root.bytes >= 64 * 1024);
    assert_eq!(measured.top_files.len(), 2);

    let held_path = tree.join("b.txt");
    let held = std::fs::File::open(&held_path).unwrap();
    let result = run_live(ActCommand::FindLockHolders(LockHolderQuery {
        paths: vec![held_path.to_string_lossy().into_owned()],
    }))
    .await
    .unwrap();
    drop(held);
    let JobResult::LockHolders(report) = result else {
        panic!("{result:?}")
    };
    let me = report
        .holders
        .iter()
        .find(|holder| holder.process.pid == std::process::id())
        .expect("this test process holds the file");
    assert!(matches!(me.policy, HolderPolicy::Denied { .. }));

    let result = run_live(delete(&[&tree_path])).await.unwrap();
    let JobResult::Deleted(report) = result else {
        panic!("{result:?}")
    };
    assert_eq!(report.items, 4, "two files and two folders");
    assert!(report.failures.is_empty());
    assert!(!tree.exists());
    let _ = std::fs::remove_dir_all(&dir);
}
