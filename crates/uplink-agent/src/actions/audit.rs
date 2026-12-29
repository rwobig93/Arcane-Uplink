//! Audit of entity actions in `actions_log`, and the caller facts (account
//! name, peer image) the audit and the Events page record.
//!
//! Rows use `rule_id` NULL and `action_kind` `entity.<kind>`. A `Change` job
//! writes a `started` row before it runs (so a crash mid-delete still leaves
//! a trace) and every job writes a `finished` row. The `outcome` column only
//! knows succeeded and failed: a `started` row is stored as succeeded and a
//! cancelled job as failed with the reason `Cancelled.`; `context_json`
//! carries the exact `phase` and `outcome`. The alerts pillar's actions log
//! reads `notify` rows only, so these never reach it.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{json, Value};
use uplink_core::action::ActionOutcome;
use uplink_proto::actions::{
    ActClass, ActCommand, ActOrigin, JobResult, JobState, JobView, ServiceVerb,
};
use uplink_store::repos::alerts::{ActionLogRecord, AlertsRepo};

use super::executor::{Account, CallerIdentity};
use crate::alerts::peer_names::PeerNames;

/// Most targets listed in one row.
pub const MAX_AUDIT_TARGETS: usize = 50;
/// Longest target text in one row, in bytes.
pub const MAX_AUDIT_TARGET_BYTES: usize = 4096;

/// The image path of a connected peer process, so the audit can say a
/// request came through the installed UAC helper without trusting the
/// request's own declaration.
pub trait PeerImages: Send + Sync + 'static {
    fn image(&self, pid: u32) -> Option<PathBuf>;
    /// Whether `image` is this agent's own executable.
    fn is_agent(&self, image: &Path) -> bool;
}

/// Account names for SIDs and uids.
pub trait AccountNames: Send + Sync + 'static {
    fn name(&self, account: &Account) -> Option<String>;
}

/// The OS account database, cached per process.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemAccountNames;

impl AccountNames for SystemAccountNames {
    fn name(&self, account: &Account) -> Option<String> {
        let actor = match account {
            Account::Sid(sid) => sid.clone(),
            Account::Uid(uid) => format!("uid {uid}"),
        };
        PeerNames::global().resolve(&actor)
    }
}

/// Resolves peer images with `QueryFullProcessImageNameW` and compares them
/// with this process's own executable.
#[derive(Debug, Clone, Default)]
pub struct SystemPeerImages {
    agent: Option<PathBuf>,
}

impl SystemPeerImages {
    pub fn new() -> Self {
        Self {
            agent: std::env::current_exe().ok(),
        }
    }
}

impl PeerImages for SystemPeerImages {
    fn image(&self, pid: u32) -> Option<PathBuf> {
        peer_image(pid)
    }

    fn is_agent(&self, image: &Path) -> bool {
        self.agent
            .as_deref()
            .is_some_and(|agent| same_path(agent, image))
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

#[cfg(windows)]
fn peer_image(pid: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: plain query; the handle is closed below on every path.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = vec![0u16; 32 * 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: `buffer` holds `len` UTF-16 units and outlives the call.
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    };
    // SAFETY: `process` was opened above and is closed exactly once.
    unsafe {
        let _ = CloseHandle(process);
    }
    result.ok()?;
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..len as usize],
    )))
}

#[cfg(not(windows))]
fn peer_image(_pid: u32) -> Option<PathBuf> {
    None
}

/// What the agent established about the caller of one `Act` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerFacts {
    pub identity: CallerIdentity,
    /// Resolved account name; `None` when the lookup failed.
    pub account_name: Option<String>,
    /// Windows: the peer's image, resolved by the agent.
    pub image: Option<PathBuf>,
    /// The peer image is this agent's own executable (the UAC helper).
    pub image_is_agent: bool,
    pub origin: ActOrigin,
}

impl CallerFacts {
    pub fn resolve(
        identity: CallerIdentity,
        origin: ActOrigin,
        names: &dyn AccountNames,
        images: &dyn PeerImages,
    ) -> Self {
        let account_name = names.name(&identity.account);
        let image = match identity.account {
            Account::Sid(_) => identity.pid.and_then(|pid| images.image(pid)),
            Account::Uid(_) => None,
        };
        let image_is_agent = image.as_deref().is_some_and(|path| images.is_agent(path));
        Self {
            identity,
            account_name,
            image,
            image_is_agent,
            origin,
        }
    }

    /// The account name, or the raw SID or uid when it could not be resolved.
    pub fn account_label(&self) -> String {
        self.account_name
            .clone()
            .unwrap_or_else(|| self.identity.account.to_string())
    }

    /// The requesting SID the UAC helper declared, when there is one.
    pub fn requested_by(&self) -> Option<&str> {
        match &self.origin {
            ActOrigin::UacHelper { requested_by } => requested_by.as_deref(),
            ActOrigin::Direct => None,
        }
    }

    fn json(&self) -> Value {
        let mut caller = serde_json::Map::new();
        match &self.identity.account {
            Account::Sid(sid) => caller.insert("sid".into(), json!(sid)),
            Account::Uid(uid) => caller.insert("uid".into(), json!(uid)),
        };
        caller.insert("pid".into(), json!(self.identity.pid));
        caller.insert("account".into(), json!(self.account_name));
        caller.insert("elevated".into(), json!(self.identity.elevated));
        if let Account::Sid(_) = self.identity.account {
            caller.insert(
                "image".into(),
                json!(self.image.as_ref().map(|path| path.to_string_lossy())),
            );
            caller.insert("image_is_agent".into(), json!(self.image_is_agent));
        }
        Value::Object(caller)
    }
}

/// The `action_kind` of a command's audit rows.
pub fn action_kind(command: &ActCommand) -> &'static str {
    match command {
        ActCommand::KillProcess(_) => "entity.kill_process",
        ActCommand::ControlService(control) => match control.verb {
            ServiceVerb::Stop => "entity.service_stop",
            ServiceVerb::Start => "entity.service_start",
            ServiceVerb::Restart => "entity.service_restart",
        },
        ActCommand::DeletePaths(_) => "entity.delete",
        ActCommand::ForceDelete(_) => "entity.force_delete",
        ActCommand::FindLockHolders(_) => "entity.lock_holders",
        ActCommand::MeasureTree(_) => "entity.measure",
        ActCommand::ListDeletedOpenFiles => "entity.deleted_open_files",
    }
}

/// Everything a command names, as audit text, capped.
fn targets(command: &ActCommand) -> Vec<String> {
    let process = |target: &uplink_proto::actions::ProcessTarget| {
        format!("process {} (pid {})", target.name, target.pid)
    };
    let mut targets: Vec<String> = match command {
        ActCommand::KillProcess(kill) => vec![process(&kill.target)],
        ActCommand::ControlService(control) => vec![format!("service {}", control.name)],
        ActCommand::ForceDelete(force) => force
            .paths
            .iter()
            .cloned()
            .chain(force.terminate.iter().map(process))
            .chain(
                force
                    .stop_services
                    .iter()
                    .map(|name| format!("service {name}")),
            )
            .collect(),
        other => other.paths().into_iter().map(str::to_string).collect(),
    };
    targets.truncate(MAX_AUDIT_TARGETS);
    for target in &mut targets {
        truncate_on_char_boundary(target, MAX_AUDIT_TARGET_BYTES);
    }
    targets
}

fn truncate_on_char_boundary(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// `items` and `bytes` a finished job reports.
pub fn result_counts(state: &JobState) -> (Option<u64>, Option<u64>) {
    match state {
        JobState::Succeeded(result) => match result {
            JobResult::Deleted(report) | JobResult::ScheduledAtRestart(report) => {
                (Some(report.items), Some(report.bytes))
            }
            JobResult::LockHolders(report) => (Some(report.holders.len() as u64), None),
            JobResult::Measured(tree) => (Some(tree.root.files), Some(tree.root.bytes)),
            JobResult::DeletedOpenFiles(files) => (
                Some(files.len() as u64),
                Some(files.iter().map(|file| file.bytes).sum()),
            ),
            JobResult::ServiceStates(states) => (Some(states.len() as u64), None),
            JobResult::Done => (None, None),
        },
        JobState::Running | JobState::Failed(_) | JobState::Cancelled => (None, None),
    }
}

/// Stable lowercase outcome of a job state.
pub fn outcome_label(state: &JobState) -> &'static str {
    match state {
        JobState::Running => "running",
        JobState::Succeeded(_) => "succeeded",
        JobState::Failed(_) => "failed",
        JobState::Cancelled => "cancelled",
    }
}

/// One `actions_log` row for an entity action.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRecord {
    pub action_kind: &'static str,
    pub at_ms: i64,
    pub outcome: ActionOutcome,
    pub context: Value,
}

impl AuditRecord {
    /// The row for `job` at its start (`Running`) or end.
    pub fn of(command: &ActCommand, caller: &CallerFacts, job: &JobView, at_ms: i64) -> Self {
        let phase = if job.state.is_finished() {
            "finished"
        } else {
            "started"
        };
        let outcome = match &job.state {
            JobState::Running | JobState::Succeeded(_) => ActionOutcome::Succeeded,
            JobState::Failed(failure) => ActionOutcome::Failed {
                reason: failure.message.clone(),
            },
            JobState::Cancelled => ActionOutcome::Failed {
                reason: "Cancelled.".into(),
            },
        };
        let (items, bytes) = result_counts(&job.state);
        let origin = match &caller.origin {
            ActOrigin::Direct => "direct",
            ActOrigin::UacHelper { .. } => "uac_helper",
        };
        let context = json!({
            "job_id": job.id.as_str(),
            "phase": phase,
            "outcome": outcome_label(&job.state),
            "class": match command.class() {
                ActClass::Inspect => "inspect",
                ActClass::Change => "change",
            },
            "caller": caller.json(),
            "origin": origin,
            "requested_by": caller.requested_by(),
            "targets": targets(command),
            "acknowledged_warning": command.acknowledged_warning(),
            "counts": {
                "targets": command.target_count(),
                "items": items,
                "bytes": bytes,
            },
        });
        Self {
            action_kind: action_kind(command),
            at_ms,
            outcome,
            context,
        }
    }
}

/// Where entity-action audit rows go.
#[async_trait]
pub trait ActionAudit: Send + Sync + 'static {
    /// Best effort: a failed write is logged, never surfaced to the caller.
    async fn record(&self, record: AuditRecord);
}

/// [`ActionAudit`] over the store's `actions_log`.
#[derive(Clone)]
pub struct StoreActionAudit {
    repo: AlertsRepo,
}

impl StoreActionAudit {
    pub fn new(repo: AlertsRepo) -> Self {
        Self { repo }
    }
}

#[async_trait]
impl ActionAudit for StoreActionAudit {
    async fn record(&self, record: AuditRecord) {
        let kind = record.action_kind;
        let row = ActionLogRecord {
            rule_id: None,
            app_identity_id: None,
            action_kind: kind.to_string(),
            fired_at_unix_ms: record.at_ms,
            outcome: record.outcome,
            context_json: Some(record.context.to_string()),
        };
        if let Err(err) = self.repo.record_action(row).await {
            tracing::error!(%err, kind, "entity action audit row not written");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::persistence::StoreAlertsPersistence;
    use crate::runtime::test_support::TempStore;
    use uplink_proto::actions::{
        ActionErrorCode, ActionFailure, DeletePaths, DeleteReport, JobId, JobKind,
    };
    use uplink_proto::query::{EventQuery, TimeRange};

    pub(crate) struct FixedImages {
        pub image: Option<PathBuf>,
        pub agent: bool,
    }

    impl PeerImages for FixedImages {
        fn image(&self, _pid: u32) -> Option<PathBuf> {
            self.image.clone()
        }
        fn is_agent(&self, _image: &Path) -> bool {
            self.agent
        }
    }

    pub(crate) struct NoNames;

    impl AccountNames for NoNames {
        fn name(&self, _account: &Account) -> Option<String> {
            None
        }
    }

    fn caller(origin: ActOrigin, agent: bool) -> CallerFacts {
        CallerFacts::resolve(
            CallerIdentity {
                account: Account::Sid("S-1-5-21-9-500".into()),
                pid: Some(7),
                start_time: None,
                elevated: true,
                system: false,
            },
            origin,
            &NoNames,
            &FixedImages {
                image: Some(PathBuf::from(
                    r"C:\Program Files\Arcane Uplink\uplink-agent.exe",
                )),
                agent,
            },
        )
    }

    fn delete(count: usize) -> ActCommand {
        ActCommand::DeletePaths(DeletePaths {
            paths: (0..count)
                .map(|i| format!("/tmp/{i}-{}", "x".repeat(5000)))
                .collect(),
            acknowledge_warning: true,
        })
    }

    fn job(state: JobState) -> JobView {
        JobView {
            id: JobId::generate(),
            kind: JobKind::DeletePaths,
            state,
            progress: None,
            started_at_ms: 1,
            finished_at_ms: Some(2),
            deleted_items: None,
        }
    }

    #[test]
    fn a_row_carries_origin_caller_and_capped_targets() {
        let facts = caller(
            ActOrigin::UacHelper {
                requested_by: Some("S-1-5-21-9-1001".into()),
            },
            true,
        );
        let record = AuditRecord::of(
            &delete(60),
            &facts,
            &job(JobState::Succeeded(JobResult::Deleted(DeleteReport {
                items: 3,
                bytes: 10,
                failures: Vec::new(),
            }))),
            5,
        );
        assert_eq!(record.action_kind, "entity.delete");
        assert_eq!(record.outcome, ActionOutcome::Succeeded);
        let context = &record.context;
        assert_eq!(context["origin"], "uac_helper");
        assert_eq!(context["requested_by"], "S-1-5-21-9-1001");
        assert_eq!(context["caller"]["image_is_agent"], true);
        assert_eq!(context["caller"]["sid"], "S-1-5-21-9-500");
        assert_eq!(context["phase"], "finished");
        assert_eq!(context["counts"]["items"], 3);
        assert_eq!(context["counts"]["targets"], 60);
        let targets = context["targets"].as_array().unwrap();
        assert_eq!(targets.len(), MAX_AUDIT_TARGETS);
        assert!(targets
            .iter()
            .all(|t| t.as_str().unwrap().len() <= MAX_AUDIT_TARGET_BYTES));
        assert_eq!(facts.account_label(), "S-1-5-21-9-500");
    }

    #[test]
    fn cancelled_and_failed_jobs_keep_their_outcome() {
        let facts = caller(ActOrigin::Direct, false);
        let cancelled = AuditRecord::of(&delete(1), &facts, &job(JobState::Cancelled), 1);
        assert_eq!(cancelled.context["outcome"], "cancelled");
        assert!(matches!(cancelled.outcome, ActionOutcome::Failed { .. }));
        let failed = AuditRecord::of(
            &delete(1),
            &facts,
            &job(JobState::Failed(ActionFailure::new(
                ActionErrorCode::InUse,
                "In use.",
            ))),
            1,
        );
        assert_eq!(
            failed.outcome,
            ActionOutcome::Failed {
                reason: "In use.".into()
            }
        );
        assert_eq!(failed.context["caller"]["image_is_agent"], false);
        assert_eq!(failed.context["origin"], "direct");
    }

    /// The alerts pillar's `ActionsLog` read must never show entity rows.
    #[tokio::test]
    async fn entity_rows_never_reach_the_alerts_actions_log() {
        let temp = TempStore::open().await;
        let audit = StoreActionAudit::new(temp.store.alerts());
        let facts = caller(ActOrigin::Direct, false);
        audit
            .record(AuditRecord::of(
                &delete(1),
                &facts,
                &job(JobState::Cancelled),
                1_000,
            ))
            .await;
        let rows = temp
            .store
            .alerts()
            .query_actions(
                None,
                Some("entity.delete"),
                uplink_store::RowQuery::new(uplink_store::TimeRange::from_unix_ms(0, i64::MAX), 10),
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record.rule_id, None);
        let persistence = StoreAlertsPersistence::new(temp.store.alerts());
        assert!(persistence
            .actions_log(EventQuery::new(TimeRange::new(0, i64::MAX), 100))
            .unwrap()
            .is_empty());
    }
}
