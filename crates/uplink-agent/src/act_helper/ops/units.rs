//! Stopping, starting and restarting systemd system services.
//!
//! Only system `.service` units are in scope; user units are not reachable
//! from the system manager. Every name is checked by the service policy as
//! sent and again as the canonical unit id systemd resolved it to, so an
//! alias cannot reach a protected unit. A stop or restart also stops the
//! active units that `Requires=` or `BindsTo=` the target (systemd's own
//! propagation), so those are listed first and need the caller's consent
//! and the policy's.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use async_trait::async_trait;
use uplink_core::entity_policy::{OsFlavor, ServiceOp, ServicePolicy};
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, JobResult, ServiceControl, ServiceState, ServiceVerb,
};

use crate::actions::{CancelToken, TargetGuard};

/// Most units visited while collecting dependents.
pub const MAX_DEPENDENT_SCAN: usize = 64;
/// Longest wait for one systemd job.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(90);

const SERVICE_SUFFIX: &str = ".service";

/// One unit as systemd describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitInfo {
    /// The canonical name (aliases resolve to it).
    pub id: String,
    pub description: Option<String>,
    /// `loaded`, `not-found`, `masked`, ...
    pub load_state: String,
    /// `active`, `inactive`, `failed`, `activating`, ...
    pub active_state: String,
    pub required_by: Vec<String>,
    pub bound_by: Vec<String>,
    /// The service's `Result` (`success`, `exit-code`, `timeout`, ...).
    pub result: Option<String>,
}

impl UnitInfo {
    pub fn is_active(&self) -> bool {
        matches!(
            self.active_state.as_str(),
            "active" | "activating" | "reloading" | "refreshing"
        )
    }

    fn state(&self) -> ServiceState {
        ServiceState {
            name: self.id.clone(),
            display_name: self.description.clone().filter(|d| !d.is_empty()),
            active: self.active_state == "active",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemdError {
    /// A D-Bus error reply from systemd: its error name and text.
    Method { name: String, message: String },
    /// The bus itself failed.
    Bus(String),
    /// The job did not finish in time.
    Timeout,
}

/// The systemd manager calls the controller needs.
#[async_trait]
pub trait SystemdApi: Send + Sync + 'static {
    /// `Manager.LoadUnit` and the unit's properties.
    async fn load_unit(&self, name: &str) -> Result<UnitInfo, SystemdError>;

    /// Runs `verb` on `unit` with mode `replace` and waits for its
    /// `JobRemoved`; returns the job result (`done`, `failed`, ...).
    async fn run_job(
        &self,
        verb: ServiceVerb,
        unit: &str,
        timeout: Duration,
    ) -> Result<String, SystemdError>;
}

fn op_name(op: ServiceOp) -> &'static str {
    match op {
        ServiceOp::Stop => "stopped",
        ServiceOp::Start => "started",
        ServiceOp::Restart => "restarted",
    }
}

/// systemd errors as action failures. systemd's own text is kept: it says
/// why, for example that a unit refuses manual stops.
fn failure(error: SystemdError, unit: &str, op: ServiceOp) -> ActionFailure {
    match error {
        SystemdError::Method { name, message } => {
            let short = name.rsplit('.').next().unwrap_or(&name);
            let code = match short {
                "NoSuchUnit" | "LoadFailed" => ActionErrorCode::NotFound,
                "UnitMasked" => ActionErrorCode::Disabled,
                "OnlyByDependency" => ActionErrorCode::CannotStop,
                "AccessDenied" | "InteractiveAuthorizationRequired" => {
                    ActionErrorCode::AccessDenied
                }
                _ => ActionErrorCode::Internal,
            };
            ActionFailure::new(
                code,
                format!(
                    "systemd refused: {}",
                    sentence(&message, || format!("{unit} could not be {}", op_name(op)))
                ),
            )
        }
        SystemdError::Bus(detail) => {
            tracing::warn!(%detail, unit, "systemd call failed");
            ActionFailure::new(
                ActionErrorCode::Internal,
                "The action helper could not reach systemd. Check the system journal.",
            )
        }
        SystemdError::Timeout => ActionFailure::new(
            ActionErrorCode::Timeout,
            format!("{unit} was not {} within 90 seconds.", op_name(op)),
        ),
    }
}

/// `text` as a sentence ending with a period, or the fallback.
fn sentence(text: &str, fallback: impl FnOnce() -> String) -> String {
    let text = text.trim();
    let text = if text.is_empty() {
        fallback()
    } else {
        text.to_string()
    };
    if text.ends_with('.') {
        text
    } else {
        format!("{text}.")
    }
}

/// Applies the policy to systemd calls.
pub struct UnitController<'a> {
    systemd: &'a dyn SystemdApi,
    guard: &'a TargetGuard,
}

impl<'a> UnitController<'a> {
    pub fn new(systemd: &'a dyn SystemdApi, guard: &'a TargetGuard) -> Self {
        Self { systemd, guard }
    }

    pub async fn control(
        &self,
        control: &ServiceControl,
        cancel: &CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        let op = control.verb.op();
        let unit = self.resolve(&control.name, op).await?;
        let mut touched = vec![unit.id.clone()];
        if op != ServiceOp::Start {
            let dependents = self.active_dependents(&unit, op).await?;
            if !dependents.is_empty() && !control.include_dependents {
                return Err(dependents_running(&unit.id, op, &dependents));
            }
            touched.extend(dependents);
        }
        if cancel.is_cancelled() {
            return Err(ActionFailure::new(
                ActionErrorCode::Internal,
                "The action was stopped.",
            ));
        }
        self.run(control.verb, &unit.id, op).await?;
        let mut states = Vec::with_capacity(touched.len());
        for name in &touched {
            match self.systemd.load_unit(name).await {
                Ok(info) => states.push(info.state()),
                Err(err) => tracing::debug!(?err, name, "unit state unavailable after the job"),
            }
        }
        Ok(JobResult::ServiceStates(states))
    }

    /// The canonical unit for `name`, checked by the policy before and after
    /// alias resolution.
    pub async fn resolve(&self, name: &str, op: ServiceOp) -> Result<UnitInfo, ActionFailure> {
        if !name.ends_with(SERVICE_SUFFIX) || !ServicePolicy::is_valid_name(name, OsFlavor::Linux) {
            return Err(ActionFailure::new(
                ActionErrorCode::Unsupported,
                "Only system services (names ending in .service) can be controlled here. User services are not supported.",
            ));
        }
        self.guard.check_service(name, op)?;
        let unit = self
            .systemd
            .load_unit(name)
            .await
            .map_err(|err| failure(err, name, op))?;
        if unit.load_state == "not-found" {
            return Err(ActionFailure::new(
                ActionErrorCode::NotFound,
                format!("The service {name} does not exist."),
            ));
        }
        if unit.id != name {
            if !unit.id.ends_with(SERVICE_SUFFIX) {
                return Err(ActionFailure::new(
                    ActionErrorCode::Unsupported,
                    format!("{name} is an alias of {}, which is not a service.", unit.id),
                ));
            }
            self.guard.check_service(&unit.id, op)?;
        }
        Ok(unit)
    }

    /// Active units that would stop with `unit`, each passed through the
    /// policy when it is a service.
    pub async fn active_dependents(
        &self,
        unit: &UnitInfo,
        op: ServiceOp,
    ) -> Result<Vec<String>, ActionFailure> {
        let mut seen: HashSet<String> = HashSet::from([unit.id.clone()]);
        let mut queue: VecDeque<String> = unit
            .required_by
            .iter()
            .chain(&unit.bound_by)
            .cloned()
            .collect();
        let mut active = Vec::new();
        while let Some(name) = queue.pop_front() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if seen.len() > MAX_DEPENDENT_SCAN {
                return Err(ActionFailure::new(
                    ActionErrorCode::TooMany,
                    format!(
                        "Too many units depend on {} to change it from here.",
                        unit.id
                    ),
                ));
            }
            let info = self
                .systemd
                .load_unit(&name)
                .await
                .map_err(|err| failure(err, &name, op))?;
            if info.is_active() {
                if info.id.ends_with(SERVICE_SUFFIX) {
                    self.guard.check_service(&info.id, op)?;
                }
                active.push(info.id.clone());
            }
            queue.extend(info.required_by.into_iter().chain(info.bound_by));
        }
        Ok(active)
    }

    /// Runs one job and maps its result.
    pub async fn run(
        &self,
        verb: ServiceVerb,
        unit: &str,
        op: ServiceOp,
    ) -> Result<(), ActionFailure> {
        let result = self
            .systemd
            .run_job(verb, unit, JOB_TIMEOUT)
            .await
            .map_err(|err| failure(err, unit, op))?;
        match result.as_str() {
            "done" | "skipped" => Ok(()),
            "timeout" => Err(failure(SystemdError::Timeout, unit, op)),
            "canceled" => Err(ActionFailure::new(
                ActionErrorCode::Internal,
                format!(
                    "Another request replaced this one before {unit} was {}.",
                    op_name(op)
                ),
            )),
            "dependency" => Err(ActionFailure::new(
                ActionErrorCode::Internal,
                format!(
                    "{unit} was not {} because a unit it needs failed.",
                    op_name(op)
                ),
            )),
            other => {
                let detail = self
                    .systemd
                    .load_unit(unit)
                    .await
                    .ok()
                    .and_then(|info| info.result)
                    .filter(|result| result != "success")
                    .unwrap_or_else(|| other.to_string());
                let code = match op {
                    ServiceOp::Stop => ActionErrorCode::CannotStop,
                    ServiceOp::Start | ServiceOp::Restart => ActionErrorCode::Internal,
                };
                Err(ActionFailure::new(
                    code,
                    format!(
                        "{unit} could not be {} ({detail}). See journalctl -u {unit}.",
                        op_name(op)
                    ),
                ))
            }
        }
    }
}

fn dependents_running(unit: &str, op: ServiceOp, dependents: &[String]) -> ActionFailure {
    let verb = match op {
        ServiceOp::Restart => "restart",
        ServiceOp::Stop | ServiceOp::Start => "stop",
    };
    let mut failure = ActionFailure::new(
        ActionErrorCode::DependentsRunning,
        format!(
            "Other units depend on {unit} and would {verb} too: {}. {} them as well?",
            dependents.join(", "),
            if verb == "stop" { "Stop" } else { "Restart" },
        ),
    );
    failure.dependents = dependents.to_vec();
    failure
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act_helper::ops::fake::{guard, FakeSystemd};

    fn control(name: &str, verb: ServiceVerb, include: bool) -> ServiceControl {
        ServiceControl {
            name: name.into(),
            verb,
            include_dependents: include,
            acknowledge_warning: false,
        }
    }

    fn systemd_with_chain() -> FakeSystemd {
        let systemd = FakeSystemd::default();
        systemd.unit("db.service", "active", &["app.service"], &[]);
        systemd.unit("app.service", "active", &[], &["sidecar.service"]);
        systemd.unit("sidecar.service", "active", &[], &[]);
        systemd
    }

    #[tokio::test]
    async fn a_stop_with_running_dependents_needs_consent_and_stops_nothing() {
        let systemd = systemd_with_chain();
        let guard = guard(false);
        let units = UnitController::new(&systemd, &guard);
        let failure = units
            .control(
                &control("db.service", ServiceVerb::Stop, false),
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::DependentsRunning);
        assert_eq!(failure.dependents, vec!["app.service", "sidecar.service"]);
        assert!(systemd.jobs().is_empty());

        let result = units
            .control(
                &control("db.service", ServiceVerb::Stop, true),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            systemd.jobs(),
            vec![(ServiceVerb::Stop, "db.service".into())]
        );
        let JobResult::ServiceStates(states) = result else {
            panic!("states expected");
        };
        assert_eq!(states.len(), 3);
    }

    #[tokio::test]
    async fn an_alias_of_a_protected_unit_is_refused() {
        let systemd = FakeSystemd::default();
        systemd.unit("systemd-journald.service", "active", &[], &[]);
        systemd.alias("journal-alias.service", "systemd-journald.service");
        let guard = guard(true);
        let units = UnitController::new(&systemd, &guard);
        let failure = units
            .control(
                &control("journal-alias.service", ServiceVerb::Stop, true),
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Protected);
        assert!(systemd.jobs().is_empty());
    }

    #[tokio::test]
    async fn a_protected_dependent_blocks_the_stop() {
        let systemd = FakeSystemd::default();
        systemd.unit("thing.service", "active", &["dbus.service"], &[]);
        systemd.unit("dbus.service", "active", &[], &[]);
        let guard = guard(true);
        let units = UnitController::new(&systemd, &guard);
        let failure = units
            .control(
                &control("thing.service", ServiceVerb::Stop, true),
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Protected);
        assert!(systemd.jobs().is_empty());
    }

    #[tokio::test]
    async fn job_results_map_to_codes() {
        for (result, code) in [
            ("timeout", ActionErrorCode::Timeout),
            ("failed", ActionErrorCode::CannotStop),
            ("dependency", ActionErrorCode::Internal),
            ("canceled", ActionErrorCode::Internal),
        ] {
            let systemd = FakeSystemd::default();
            systemd.unit("web.service", "active", &[], &[]);
            systemd.set_result("web.service", "exit-code");
            systemd.job_result(Ok(result.into()));
            let guard = guard(false);
            let units = UnitController::new(&systemd, &guard);
            let failure = units
                .control(
                    &control("web.service", ServiceVerb::Stop, false),
                    &CancelToken::new(),
                )
                .await
                .unwrap_err();
            assert_eq!(failure.code, code, "{result}");
            if result == "failed" {
                assert!(failure.message.contains("exit-code"), "{}", failure.message);
            }
        }
    }

    #[tokio::test]
    async fn refuse_manual_stop_surfaces_systemds_text() {
        let systemd = FakeSystemd::default();
        systemd.unit("pinned.service", "active", &[], &[]);
        systemd.job_result(Err(SystemdError::Method {
            name: "org.freedesktop.systemd1.OnlyByDependency".into(),
            message: "Operation refused, unit pinned.service may be requested by dependency only (it is configured to refuse manual start/stop)".into(),
        }));
        let guard = guard(false);
        let units = UnitController::new(&systemd, &guard);
        let failure = units
            .control(
                &control("pinned.service", ServiceVerb::Stop, false),
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::CannotStop);
        assert!(failure.message.contains("refuse manual start/stop"));
        assert!(failure.message.ends_with('.'));
    }

    #[tokio::test]
    async fn user_units_and_missing_units_are_refused() {
        let systemd = FakeSystemd::default();
        let guard = guard(false);
        let units = UnitController::new(&systemd, &guard);
        let cancel = CancelToken::new();
        let socket = units
            .control(&control("cups.socket", ServiceVerb::Stop, false), &cancel)
            .await
            .unwrap_err();
        assert_eq!(socket.code, ActionErrorCode::Unsupported);
        let missing = units
            .control(&control("nope.service", ServiceVerb::Start, false), &cancel)
            .await
            .unwrap_err();
        assert_eq!(missing.code, ActionErrorCode::NotFound);
    }

    #[tokio::test]
    async fn start_ignores_dependents() {
        let systemd = systemd_with_chain();
        let guard = guard(false);
        let units = UnitController::new(&systemd, &guard);
        units
            .control(
                &control("db.service", ServiceVerb::Start, false),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            systemd.jobs(),
            vec![(ServiceVerb::Start, "db.service".into())]
        );
    }
}
