//! Stop, start and restart a service with its dependents, through the
//! [`ScmApi`] seam so the ordering is testable without touching real
//! services.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use uplink_core::entity_policy::ServiceOp;
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, JobResult, ServiceControl, ServiceState, ServiceVerb,
};

use super::errors::{
    Win32, ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_NOT_ACTIVE,
};
use super::stopped;
use crate::actions::policy::TargetGuard;

/// `SERVICE_STATUS_PROCESS::dwCurrentState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunState {
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
}

impl RunState {
    pub(crate) fn from_raw(state: u32) -> Self {
        match state {
            1 => Self::Stopped,
            2 => Self::StartPending,
            3 => Self::StopPending,
            5 => Self::ContinuePending,
            6 => Self::PausePending,
            7 => Self::Paused,
            _ => Self::Running,
        }
    }

    pub(crate) fn is_active(self) -> bool {
        self != Self::Stopped
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ServiceStatus {
    pub state: RunState,
    pub accepts_stop: bool,
    /// `dwWaitHint`: how long the service expects its pending state to last.
    pub wait_hint: Duration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ServiceConfig {
    pub display_name: Option<String>,
    pub disabled: bool,
}

/// The Service Control Manager calls the executor needs. Errors are Win32
/// codes.
pub(crate) trait ScmApi: Send + Sync {
    fn status(&self, name: &str) -> Result<ServiceStatus, u32>;
    fn config(&self, name: &str) -> Result<ServiceConfig, u32>;
    /// Running services that depend on `name`, in the order to stop them.
    fn active_dependents(&self, name: &str) -> Result<Vec<String>, u32>;
    /// Sends `SERVICE_CONTROL_STOP`.
    fn stop(&self, name: &str) -> Result<(), u32>;
    fn start(&self, name: &str) -> Result<(), u32>;
    /// Running Win32 services hosted by process `pid`.
    fn hosted_by(&self, pid: u32) -> Result<Vec<String>, u32>;
}

/// How long to wait for a pending state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaitPolicy {
    /// Most time one service may take to stop or start.
    pub cap: Duration,
    pub min_poll: Duration,
    pub max_poll: Duration,
}

impl Default for WaitPolicy {
    fn default() -> Self {
        Self {
            cap: Duration::from_secs(30),
            min_poll: Duration::from_millis(100),
            max_poll: Duration::from_secs(1),
        }
    }
}

impl WaitPolicy {
    /// A tenth of the wait hint, as the SCM documentation suggests, within
    /// the poll bounds.
    fn poll(&self, hint: Duration) -> Duration {
        (hint / 10).clamp(self.min_poll, self.max_poll.max(self.min_poll))
    }
}

/// Controls services for one job.
pub(crate) struct ServiceController<'a> {
    pub scm: &'a dyn ScmApi,
    pub guard: &'a TargetGuard,
    pub wait: WaitPolicy,
    pub cancel: &'a AtomicBool,
    touched: Vec<String>,
}

impl<'a> ServiceController<'a> {
    pub(crate) fn new(scm: &'a dyn ScmApi, guard: &'a TargetGuard, cancel: &'a AtomicBool) -> Self {
        Self {
            scm,
            guard,
            wait: WaitPolicy::default(),
            cancel,
            touched: Vec::new(),
        }
    }

    pub(crate) fn with_wait(mut self, wait: WaitPolicy) -> Self {
        self.wait = wait;
        self
    }

    /// `ControlService`: the policy on the service and every dependent it
    /// would touch runs before any control call.
    pub(crate) fn control(mut self, request: &ServiceControl) -> Result<JobResult, ActionFailure> {
        let name = request.name.as_str();
        self.guard.check_service(name, request.verb.op())?;
        match request.verb {
            ServiceVerb::Stop => {
                self.stop_with_dependents(name, request.include_dependents, ServiceOp::Stop)?;
            }
            ServiceVerb::Start => self.start(name)?,
            ServiceVerb::Restart => {
                let status = self.status(name)?;
                if status.state.is_active() {
                    let dependents = self.stop_with_dependents(
                        name,
                        request.include_dependents,
                        ServiceOp::Restart,
                    )?;
                    self.start(name)?;
                    // Start order is the reverse of stop order.
                    for dependent in dependents.iter().rev() {
                        self.check_cancel()?;
                        self.start(dependent)?;
                    }
                } else {
                    self.start(name)?;
                }
            }
        }
        Ok(JobResult::ServiceStates(self.final_states()))
    }

    /// Stops `name` for a force delete; dependents must already be stopped.
    pub(crate) fn stop_for_holder(&mut self, name: &str) -> Result<(), ActionFailure> {
        self.guard.check_service(name, ServiceOp::Stop)?;
        self.stop_with_dependents(name, false, ServiceOp::Stop)
            .map(|_| ())
    }

    /// Stops `name`, first stopping its running dependents when allowed.
    /// Returns the dependents that were stopped, in stop order.
    fn stop_with_dependents(
        &mut self,
        name: &str,
        include_dependents: bool,
        op: ServiceOp,
    ) -> Result<Vec<String>, ActionFailure> {
        let status = self.status(name)?;
        if !status.state.is_active() {
            self.touch(name);
            return Ok(Vec::new());
        }
        let dependents = self
            .scm
            .active_dependents(name)
            .map_err(|code| Win32::failure_for(name, code))?;
        if !dependents.is_empty() && !include_dependents {
            return Err(Self::dependents_running(name, dependents));
        }
        for dependent in &dependents {
            self.guard.check_service(dependent, op)?;
        }
        if status.state == RunState::Running && !status.accepts_stop {
            return Err(ActionFailure::new(
                ActionErrorCode::CannotStop,
                format!("{name}: The service can't be stopped while Windows is running."),
            ));
        }
        for dependent in &dependents {
            self.check_cancel()?;
            self.stop_one(dependent)?;
        }
        self.check_cancel()?;
        self.stop_one(name)?;
        Ok(dependents)
    }

    fn dependents_running(name: &str, dependents: Vec<String>) -> ActionFailure {
        ActionFailure {
            dependents: dependents.clone(),
            ..ActionFailure::new(
                ActionErrorCode::DependentsRunning,
                format!(
                    "Other running services depend on {name}: {}. Stop them too to continue.",
                    dependents.join(", ")
                ),
            )
        }
    }

    fn stop_one(&mut self, name: &str) -> Result<(), ActionFailure> {
        self.touch(name);
        match self.scm.stop(name) {
            Ok(()) | Err(ERROR_SERVICE_NOT_ACTIVE) => {}
            Err(ERROR_DEPENDENT_SERVICES_RUNNING) => {
                let dependents = self.scm.active_dependents(name).unwrap_or_default();
                return Err(Self::dependents_running(name, dependents));
            }
            Err(code) => return Err(Win32::failure_for(name, code)),
        }
        self.wait_for(name, RunState::Stopped, "stop")
    }

    fn start(&mut self, name: &str) -> Result<(), ActionFailure> {
        let status = self.status(name)?;
        self.touch(name);
        if matches!(status.state, RunState::Running | RunState::StartPending) {
            return self.wait_for(name, RunState::Running, "start");
        }
        if status.state == RunState::StopPending {
            self.wait_for(name, RunState::Stopped, "stop")?;
        }
        let config = self
            .scm
            .config(name)
            .map_err(|code| Win32::failure_for(name, code))?;
        if config.disabled {
            return Err(Self::disabled(name));
        }
        match self.scm.start(name) {
            Ok(()) | Err(ERROR_SERVICE_ALREADY_RUNNING) => {}
            Err(code) if Win32::code(code) == ActionErrorCode::Disabled => {
                return Err(Self::disabled(name))
            }
            Err(code) => return Err(Win32::failure_for(name, code)),
        }
        self.wait_for(name, RunState::Running, "start")
    }

    fn disabled(name: &str) -> ActionFailure {
        ActionFailure::new(
            ActionErrorCode::Disabled,
            format!("{name} is turned off. Turn the service on in Services first."),
        )
    }

    /// Polls until `target`, honouring the service's wait hint, for at most
    /// the policy's cap.
    fn wait_for(&self, name: &str, target: RunState, verb: &str) -> Result<(), ActionFailure> {
        let began = Instant::now();
        loop {
            let status = self.status(name)?;
            if status.state == target {
                return Ok(());
            }
            // A service that fails while starting falls back to stopped
            // long before the cap.
            if target == RunState::Running && status.state == RunState::Stopped {
                return Err(ActionFailure::new(
                    ActionErrorCode::Internal,
                    format!("{name} did not {verb}. Check the System log in Event Viewer."),
                ));
            }
            let elapsed = began.elapsed();
            if elapsed >= self.wait.cap {
                return Err(ActionFailure::new(
                    ActionErrorCode::Timeout,
                    format!(
                        "{name} did not {verb} within {} seconds.",
                        self.wait.cap.as_secs().max(1)
                    ),
                ));
            }
            let pause = self
                .wait
                .poll(status.wait_hint)
                .min(self.wait.cap - elapsed);
            std::thread::sleep(pause);
        }
    }

    fn status(&self, name: &str) -> Result<ServiceStatus, ActionFailure> {
        self.scm
            .status(name)
            .map_err(|code| Win32::failure_for(name, code))
    }

    fn check_cancel(&self) -> Result<(), ActionFailure> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(stopped())
        } else {
            Ok(())
        }
    }

    fn touch(&mut self, name: &str) {
        if !self
            .touched
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
        {
            self.touched.push(name.to_string());
        }
    }

    fn final_states(&self) -> Vec<ServiceState> {
        self.touched
            .iter()
            .map(|name| ServiceState {
                name: name.clone(),
                display_name: self.scm.config(name).ok().and_then(|c| c.display_name),
                active: self
                    .scm
                    .status(name)
                    .map(|status| status.state.is_active())
                    .unwrap_or(false),
            })
            .collect()
    }
}
