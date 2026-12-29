//! Entity actions as `entity_action` events, so the people who use the
//! machine see every privileged action Arcane Uplink performed, not only the
//! hidden `actions_log` row.
//!
//! Targets are named by process or service name, or by the file or folder
//! name alone: an event is visible to every user, so the full path of a
//! private folder never appears in a field or in `path`.

use uplink_proto::actions::{ActClass, ActCommand, ActOrigin, JobState, JobView, ServiceVerb};
use uplink_proto::events::{field, Criticality, EventKind};

use super::sink::EventDraft;
use crate::actions::audit::{outcome_label, result_counts, CallerFacts};
use crate::actions::Account;

/// Longest failure message carried in [`field::REASON`], in bytes.
pub const MAX_REASON_BYTES: usize = 300;

/// Builds the event for one finished entity-action job.
pub struct EntityActionEvents;

impl EntityActionEvents {
    /// `None` while the job is still running.
    pub fn draft(command: &ActCommand, caller: &CallerFacts, job: &JobView) -> Option<EventDraft> {
        if !job.state.is_finished() {
            return None;
        }
        let action = Self::action(command);
        let outcome = outcome_label(&job.state);
        let account = caller.account_label();
        let target = Self::target(command);
        let label = Self::action_label(action);
        let title = match &job.state {
            JobState::Succeeded(_) => format!("{label}: done"),
            JobState::Cancelled => format!("{label}: cancelled"),
            JobState::Failed(_) | JobState::Running => format!("{label}: failed"),
        };
        let summary = match &target {
            Some(target) => format!("{target}, for {account}"),
            None => format!("For {account}"),
        };
        let (items, bytes) = result_counts(&job.state);
        let reason = match &job.state {
            JobState::Failed(failure) => Some(bounded(&failure.message, MAX_REASON_BYTES)),
            _ => None,
        };
        let requested_by = caller
            .requested_by()
            .filter(|declared| !Self::same_account(declared, caller))
            .map(str::to_string);
        let mut draft = EventDraft::new(
            EventKind::EntityAction,
            job.finished_at_ms.unwrap_or(job.started_at_ms),
            title,
            summary,
        )
        .with_dedup_key(format!("entity:{}", job.id))
        .with_field(field::ACTION, action)
        .with_field(field::OUTCOME, outcome)
        .with_field(field::ACCOUNT, account)
        .with_field(field::TARGET, target.unwrap_or_default())
        .with_field(
            field::ITEMS,
            items.map(|n| n.to_string()).unwrap_or_default(),
        )
        .with_field(
            field::BYTES,
            bytes.map(|n| n.to_string()).unwrap_or_default(),
        )
        .with_field(field::REASON, reason.unwrap_or_default())
        .with_field(field::APPROVAL, Self::approval(caller))
        .with_field(field::REQUESTED_BY, requested_by.unwrap_or_default());
        if command.class() == ActClass::Inspect {
            draft = draft.with_criticality_cap(Criticality::Log);
        }
        Some(draft)
    }

    /// One of [`field::ACTIONS`].
    pub fn action(command: &ActCommand) -> &'static str {
        match command {
            ActCommand::KillProcess(_) => "end_process",
            ActCommand::ControlService(control) => match control.verb {
                ServiceVerb::Stop => "stop_service",
                ServiceVerb::Start => "start_service",
                ServiceVerb::Restart => "restart_service",
            },
            ActCommand::DeletePaths(_) => "delete",
            ActCommand::ForceDelete(_) => "force_delete",
            ActCommand::FindLockHolders(_) => "find_lock_holders",
            ActCommand::MeasureTree(_) => "measure",
            ActCommand::ListDeletedOpenFiles => "deleted_open_files",
        }
    }

    fn action_label(action: &str) -> &'static str {
        match action {
            "end_process" => "End process",
            "stop_service" => "Stop service",
            "start_service" => "Start service",
            "restart_service" => "Restart service",
            "delete" => "Delete permanently",
            "force_delete" => "Force delete",
            "find_lock_holders" => "Find what's using a file",
            "measure" => "Measure folder size",
            "deleted_open_files" => "Find deleted files still in use",
            _ => "Arcane Uplink action",
        }
    }

    /// Process or service name, or the file or folder name only.
    fn target(command: &ActCommand) -> Option<String> {
        let names = |paths: Vec<&str>| -> Option<String> {
            let first = leaf(paths.first()?);
            Some(match paths.len() {
                1 => first.to_string(),
                2 => format!("{first} and 1 more"),
                n => format!("{first} and {} more", n - 1),
            })
        };
        match command {
            ActCommand::KillProcess(kill) => Some(leaf(&kill.target.name).to_string()),
            ActCommand::ControlService(control) => Some(control.name.clone()),
            ActCommand::DeletePaths(_)
            | ActCommand::FindLockHolders(_)
            | ActCommand::ForceDelete(_)
            | ActCommand::MeasureTree(_) => names(command.paths()),
            ActCommand::ListDeletedOpenFiles => None,
        }
    }

    /// `system` for LocalSystem or root; on Windows `uac_prompt` only when the
    /// helper declared itself and the agent verified the peer image is its own
    /// executable, otherwise `elevated_app`; on Linux `polkit`.
    fn approval(caller: &CallerFacts) -> &'static str {
        if caller.identity.system {
            return "system";
        }
        match caller.identity.account {
            Account::Sid(_) => match caller.origin {
                ActOrigin::UacHelper { .. } if caller.image_is_agent => "uac_prompt",
                _ => "elevated_app",
            },
            Account::Uid(_) => "polkit",
        }
    }

    fn same_account(declared: &str, caller: &CallerFacts) -> bool {
        match &caller.identity.account {
            Account::Sid(sid) => sid.eq_ignore_ascii_case(declared),
            Account::Uid(uid) => declared == uid.to_string(),
        }
    }
}

/// The last component of a Windows or Unix path.
fn leaf(path: &str) -> &str {
    path.trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

fn bounded(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max - 3;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::actions::audit::{AccountNames, PeerImages};
    use crate::actions::CallerIdentity;
    use uplink_proto::actions::{
        ActionErrorCode, ActionFailure, DeletePaths, DeleteReport, JobId, JobKind, JobResult,
        MeasureTree,
    };

    struct Names(Option<&'static str>);

    impl AccountNames for Names {
        fn name(&self, _account: &Account) -> Option<String> {
            self.0.map(str::to_string)
        }
    }

    struct Images(bool);

    impl PeerImages for Images {
        fn image(&self, _pid: u32) -> Option<PathBuf> {
            Some(PathBuf::from(
                r"C:\Program Files\Arcane Uplink\uplink-agent.exe",
            ))
        }
        fn is_agent(&self, _image: &std::path::Path) -> bool {
            self.0
        }
    }

    fn windows_caller(
        origin: ActOrigin,
        verified: bool,
        name: Option<&'static str>,
    ) -> CallerFacts {
        CallerFacts::resolve(
            CallerIdentity {
                account: Account::Sid("S-1-5-21-1-500".into()),
                pid: Some(9),
                start_time: None,
                elevated: true,
                system: false,
            },
            origin,
            &Names(name),
            &Images(verified),
        )
    }

    fn delete() -> ActCommand {
        ActCommand::DeletePaths(DeletePaths {
            paths: vec![r"C:\Users\alice\Secret Project\plan.docx".into()],
            acknowledge_warning: false,
        })
    }

    fn job(state: JobState) -> JobView {
        JobView {
            id: JobId("0123456789abcdef0123456789abcdef".into()),
            kind: JobKind::DeletePaths,
            state,
            progress: None,
            started_at_ms: 10,
            finished_at_ms: Some(20),
            deleted_items: None,
        }
    }

    fn value<'a>(draft: &'a EventDraft, key: &str) -> Option<&'a str> {
        draft
            .fields
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.value.as_str())
    }

    #[test]
    fn a_succeeded_delete_names_the_file_only() {
        let caller = windows_caller(ActOrigin::Direct, false, Some(r"PC\alice"));
        let draft = EntityActionEvents::draft(
            &delete(),
            &caller,
            &job(JobState::Succeeded(JobResult::Deleted(DeleteReport {
                items: 1,
                bytes: 2048,
                failures: Vec::new(),
            }))),
        )
        .unwrap();
        assert_eq!(draft.kind, EventKind::EntityAction);
        assert_eq!(value(&draft, field::ACTION), Some("delete"));
        assert_eq!(value(&draft, field::OUTCOME), Some("succeeded"));
        assert_eq!(value(&draft, field::TARGET), Some("plan.docx"));
        assert_eq!(value(&draft, field::ITEMS), Some("1"));
        assert_eq!(value(&draft, field::BYTES), Some("2048"));
        assert_eq!(value(&draft, field::ACCOUNT), Some(r"PC\alice"));
        assert_eq!(value(&draft, field::APPROVAL), Some("elevated_app"));
        assert_eq!(value(&draft, field::REQUESTED_BY), None);
        assert_eq!(draft.path, None);
        assert_eq!(
            draft.dedup_key.as_deref(),
            Some("entity:0123456789abcdef0123456789abcdef")
        );
        assert_eq!(draft.criticality_cap, None);
        let everything = format!("{} {} {:?}", draft.title, draft.summary, draft.fields);
        assert!(!everything.contains("Secret Project"), "{everything}");
    }

    #[test]
    fn approval_follows_the_verified_helper_image() {
        let helper = |verified| {
            let caller = windows_caller(
                ActOrigin::UacHelper {
                    requested_by: Some("S-1-5-21-1-500".into()),
                },
                verified,
                None,
            );
            EntityActionEvents::draft(&delete(), &caller, &job(JobState::Cancelled)).unwrap()
        };
        assert_eq!(value(&helper(true), field::APPROVAL), Some("uac_prompt"));
        assert_eq!(value(&helper(false), field::APPROVAL), Some("elevated_app"));
        // Same account as declared: no requested-by field.
        assert_eq!(value(&helper(true), field::REQUESTED_BY), None);
        // Unresolved account names fall back to the SID.
        assert_eq!(value(&helper(true), field::ACCOUNT), Some("S-1-5-21-1-500"));
    }

    #[test]
    fn requested_by_appears_only_when_it_differs() {
        let caller = windows_caller(
            ActOrigin::UacHelper {
                requested_by: Some("S-1-5-21-1-1001".into()),
            },
            true,
            Some(r"PC\admin"),
        );
        let draft =
            EntityActionEvents::draft(&delete(), &caller, &job(JobState::Cancelled)).unwrap();
        assert_eq!(value(&draft, field::REQUESTED_BY), Some("S-1-5-21-1-1001"));
        assert_eq!(value(&draft, field::OUTCOME), Some("cancelled"));
    }

    #[test]
    fn failures_carry_a_bounded_reason_and_inspections_are_log_only() {
        let caller = windows_caller(ActOrigin::Direct, false, None);
        let long = "x".repeat(5000);
        let draft = EntityActionEvents::draft(
            &delete(),
            &caller,
            &job(JobState::Failed(ActionFailure::new(
                ActionErrorCode::InUse,
                long,
            ))),
        )
        .unwrap();
        let reason = value(&draft, field::REASON).unwrap();
        assert!(reason.len() <= MAX_REASON_BYTES && reason.ends_with("..."));

        let measure = ActCommand::MeasureTree(MeasureTree {
            path: "/home/alice/private".into(),
            depth: 1,
            top_files: 0,
        });
        let linux = CallerFacts::resolve(
            CallerIdentity {
                account: Account::Uid(1000),
                pid: Some(1),
                start_time: Some(1),
                elevated: false,
                system: false,
            },
            ActOrigin::Direct,
            &Names(None),
            &Images(false),
        );
        let draft = EntityActionEvents::draft(&measure, &linux, &job(JobState::Cancelled)).unwrap();
        assert_eq!(draft.criticality_cap, Some(Criticality::Log));
        assert_eq!(value(&draft, field::APPROVAL), Some("polkit"));
        assert_eq!(value(&draft, field::TARGET), Some("private"));
        assert_eq!(value(&draft, field::ACCOUNT), Some("1000"));
        assert!(EntityActionEvents::draft(&measure, &linux, &job(JobState::Running)).is_none());
    }

    #[test]
    fn every_action_is_a_documented_value() {
        use uplink_proto::actions::{KillMode, KillProcess, ProcessStart, ProcessTarget};
        let commands = [
            delete(),
            ActCommand::ListDeletedOpenFiles,
            ActCommand::KillProcess(KillProcess {
                target: ProcessTarget {
                    pid: 1,
                    start: ProcessStart::EpochSeconds(1),
                    name: "a".into(),
                    exe_path: None,
                },
                mode: KillMode::Force,
                acknowledge_warning: false,
            }),
        ];
        for command in commands {
            assert!(field::ACTIONS.contains(&EntityActionEvents::action(&command)));
        }
    }
}
