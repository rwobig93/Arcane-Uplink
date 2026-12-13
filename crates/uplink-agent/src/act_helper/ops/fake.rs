//! Scriptable primitives and systemd for the operation tests.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use uplink_core::entity_policy::{OsFlavor, PathEnv, ProcessFacts};
use uplink_osops::delete::{DeleteProgress, DeleteReport as OsDeleteReport};
use uplink_osops::holders::{DeletedOpen, Holder, HolderKind, HolderReport};
use uplink_osops::process::{ProcessError, TerminateMode, Termination};
use uplink_osops::{scan, StartTime};
use uplink_proto::actions::{ActionErrorCode, ActionFailure, ProcessTarget, ServiceVerb};

use super::units::{SystemdApi, SystemdError, UnitInfo};
use super::{LiveProcess, Primitives};
use crate::actions::{ActionPolicy, TargetGuard};

pub fn guard(acknowledged: bool) -> TargetGuard {
    TargetGuard::new(
        ActionPolicy::new(PathEnv::linux(), OsFlavor::Linux),
        acknowledged,
    )
}

pub fn holder(pid: u32, ticks: u64, paths: &[&str], services: &[&str]) -> Holder {
    Holder {
        pid,
        start: StartTime::NativeTicks(ticks),
        name: format!("proc{pid}"),
        exe_path: Some(format!("/opt/app/proc{pid}")),
        user: Some("alice".into()),
        services: services.iter().map(|s| s.to_string()).collect(),
        kind: HolderKind::OpenFile,
        paths: paths.iter().map(|p| p.to_string()).collect(),
        critical: false,
    }
}

type Signals = Arc<Mutex<Vec<(u32, TerminateMode)>>>;

#[derive(Clone)]
pub struct FakeProcess {
    facts: ProcessFacts,
    still_running: bool,
    signals: Option<Signals>,
}

impl FakeProcess {
    pub fn new(pid: u32, name: &str) -> Self {
        Self {
            facts: ProcessFacts {
                pid,
                name: name.into(),
                exe_path: Some(format!("/opt/app/{name}")),
                ..ProcessFacts::default()
            },
            still_running: false,
            signals: None,
        }
    }

    pub fn still_running(mut self) -> Self {
        self.still_running = true;
        self
    }
}

impl LiveProcess for FakeProcess {
    fn facts(&self) -> ProcessFacts {
        self.facts.clone()
    }

    fn terminate(
        &self,
        mode: TerminateMode,
        _timeout: Duration,
    ) -> Result<Termination, ProcessError> {
        if let Some(signals) = &self.signals {
            signals.lock().push((self.facts.pid, mode));
        }
        Ok(if self.still_running && mode == TerminateMode::Graceful {
            Termination::StillRunning
        } else {
            Termination::Exited
        })
    }
}

#[derive(Default)]
pub struct FakePrimitives {
    processes: Mutex<HashMap<u32, FakeProcess>>,
    services: Mutex<HashMap<u32, String>>,
    holders: Mutex<Vec<Holder>>,
    deleted_open: Mutex<Vec<DeletedOpen>>,
    refused: Mutex<Vec<String>>,
    delete_result: Mutex<(u64, u64)>,
    signals: Signals,
    deleted: Mutex<Vec<String>>,
}

impl FakePrimitives {
    pub fn add_process(&self, mut process: FakeProcess) {
        process.signals = Some(Arc::clone(&self.signals));
        self.processes.lock().insert(process.facts.pid, process);
    }

    pub fn set_service(&self, pid: u32, unit: &str) {
        self.services.lock().insert(pid, unit.into());
    }

    pub fn add_holder(&self, holder: Holder) {
        self.holders.lock().push(holder);
    }

    pub fn add_deleted_open(&self, file: DeletedOpen) {
        self.deleted_open.lock().push(file);
    }

    pub fn refuse_path(&self, path: &str) {
        self.refused.lock().push(path.into());
    }

    pub fn set_delete_result(&self, items: u64, bytes: u64) {
        *self.delete_result.lock() = (items, bytes);
    }

    pub fn signalled(&self) -> Vec<(u32, TerminateMode)> {
        self.signals.lock().clone()
    }

    pub fn deleted(&self) -> Vec<String> {
        self.deleted.lock().clone()
    }
}

impl Primitives for FakePrimitives {
    fn open_process(&self, target: &ProcessTarget) -> Result<Box<dyn LiveProcess>, ActionFailure> {
        self.processes
            .lock()
            .get(&target.pid)
            .cloned()
            .map(|process| Box::new(process) as Box<dyn LiveProcess>)
            .ok_or_else(|| ActionFailure::new(ActionErrorCode::NotFound, "Gone."))
    }

    fn service_of(&self, pid: u32) -> Option<String> {
        self.services.lock().get(&pid).cloned()
    }

    fn find_holders(
        &self,
        _paths: &[String],
        _cancel: &AtomicBool,
    ) -> Result<HolderReport, ActionFailure> {
        Ok(HolderReport {
            holders: self.holders.lock().clone(),
            ..HolderReport::default()
        })
    }

    fn delete_path(
        &self,
        path: &str,
        guard: &TargetGuard,
        _cancel: &AtomicBool,
        progress: &dyn Fn(DeleteProgress),
    ) -> Result<OsDeleteReport, ActionFailure> {
        guard.check_path(path)?;
        if self.refused.lock().iter().any(|refused| refused == path) {
            return Err(ActionFailure::new(ActionErrorCode::InUse, "Busy."));
        }
        let (items, bytes) = *self.delete_result.lock();
        progress(DeleteProgress {
            items,
            bytes,
            current: Some(path.into()),
        });
        self.deleted.lock().push(path.into());
        Ok(OsDeleteReport {
            items,
            bytes,
            ..OsDeleteReport::default()
        })
    }

    fn deleted_open(&self, _cancel: &AtomicBool) -> Result<Vec<DeletedOpen>, ActionFailure> {
        Ok(self.deleted_open.lock().clone())
    }

    fn measure(
        &self,
        _path: &str,
        _depth: u8,
        _top_files: u16,
        _cancel: &scan::CancelToken,
    ) -> Result<scan::MeasuredTree, ActionFailure> {
        Err(ActionFailure::new(
            ActionErrorCode::Unsupported,
            "Not faked.",
        ))
    }
}

#[derive(Default)]
pub struct FakeSystemd {
    units: Mutex<HashMap<String, UnitInfo>>,
    aliases: Mutex<HashMap<String, String>>,
    job_result: Mutex<Option<Result<String, SystemdError>>>,
    jobs: Mutex<Vec<(ServiceVerb, String)>>,
}

impl FakeSystemd {
    pub fn unit(&self, id: &str, active_state: &str, required_by: &[&str], bound_by: &[&str]) {
        let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        self.units.lock().insert(
            id.into(),
            UnitInfo {
                id: id.into(),
                description: Some(format!("The {id}")),
                load_state: "loaded".into(),
                active_state: active_state.into(),
                required_by: strings(required_by),
                bound_by: strings(bound_by),
                result: Some("success".into()),
            },
        );
    }

    pub fn alias(&self, alias: &str, id: &str) {
        self.aliases.lock().insert(alias.into(), id.into());
    }

    pub fn set_result(&self, id: &str, result: &str) {
        if let Some(unit) = self.units.lock().get_mut(id) {
            unit.result = Some(result.into());
        }
    }

    pub fn job_result(&self, result: Result<String, SystemdError>) {
        *self.job_result.lock() = Some(result);
    }

    pub fn jobs(&self) -> Vec<(ServiceVerb, String)> {
        self.jobs.lock().clone()
    }
}

#[async_trait]
impl SystemdApi for FakeSystemd {
    async fn load_unit(&self, name: &str) -> Result<UnitInfo, SystemdError> {
        let id = self
            .aliases
            .lock()
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string());
        Ok(self.units.lock().get(&id).cloned().unwrap_or(UnitInfo {
            id,
            load_state: "not-found".into(),
            active_state: "inactive".into(),
            ..UnitInfo::default()
        }))
    }

    async fn run_job(
        &self,
        verb: ServiceVerb,
        unit: &str,
        _timeout: Duration,
    ) -> Result<String, SystemdError> {
        self.jobs.lock().push((verb, unit.to_string()));
        self.job_result
            .lock()
            .clone()
            .unwrap_or_else(|| Ok("done".into()))
    }
}
