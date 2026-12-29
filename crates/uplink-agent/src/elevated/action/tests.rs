use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};
use uplink_core::entity_policy::{OsFlavor, PathEnv};
use uplink_proto::actions::{
    DeletePaths, ForceDelete, JobId, JobState, JobView, KillProcess, MeasureTree, ProcessStart,
    ProcessTarget, WatchToken, MAX_PATHS,
};
use uplink_proto::elevated::{
    request_file_name, ActionBody, ElevatedEnvelope, ElevatedKind, RequestedBy, REQUEST_VERSION,
};
use uplink_proto::error::{ErrorCode, RemoteError};

use super::*;
use crate::elevated::request::digest_of;

const NOW: i64 = 1_800_000_000_000;
const SID: &str = "S-1-5-21-1-2-3-1001";

/// A reader that fails the test if a request reaches the filesystem.
struct Unreachable;

impl RequestReader for Unreachable {
    fn read(&self, path: &Path) -> Result<Vec<u8>, RequestError> {
        panic!("{} was read before its shape was checked", path.display());
    }
}

#[derive(Default)]
struct Files(HashMap<PathBuf, Vec<u8>>);

impl RequestReader for Files {
    fn read(&self, path: &Path) -> Result<Vec<u8>, RequestError> {
        self.0.get(path).cloned().ok_or(RequestError::Unreadable)
    }
}

enum Answer {
    Job,
    Ack,
    Refused,
    Unreachable,
    Never,
}

struct FakeAgent {
    answer: Answer,
    sent: Mutex<Vec<ActRequest>>,
}

impl FakeAgent {
    fn new(answer: Answer) -> Self {
        Self {
            answer,
            sent: Mutex::new(Vec::new()),
        }
    }

    fn sent(&self) -> Vec<ActRequest> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl AgentClient for FakeAgent {
    async fn submit(&self, request: ActRequest) -> Result<Response, ClientError> {
        let kind = request.command.kind();
        self.sent.lock().unwrap().push(request);
        match self.answer {
            Answer::Job => Ok(Response::Job(JobView {
                id: JobId("0123456789abcdef0123456789abcdef".into()),
                kind,
                state: JobState::Running,
                progress: None,
                started_at_ms: NOW,
                finished_at_ms: None,
                deleted_items: None,
            })),
            Answer::Ack => Ok(Response::Ack),
            Answer::Refused => Err(ClientError::Remote(RemoteError::new(
                ErrorCode::PermissionDenied,
                "no",
            ))),
            Answer::Unreachable => Err(ClientError::Io(std::io::Error::from(
                std::io::ErrorKind::NotFound,
            ))),
            Answer::Never => std::future::pending().await,
        }
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<AuditEntry>>);

impl AuditSink for Lines {
    fn append(&self, entry: &AuditEntry) {
        self.0.lock().unwrap().push(entry.clone());
    }
}

impl Lines {
    fn only(&self) -> AuditEntry {
        let lines = self.0.lock().unwrap();
        assert_eq!(lines.len(), 1, "one audit line per attempt");
        lines[0].clone()
    }
}

fn policy() -> ActionPolicy {
    ActionPolicy::new(PathEnv::windows(r"C:\Windows"), OsFlavor::Windows)
}

fn delete(paths: &[&str]) -> ActCommand {
    ActCommand::DeletePaths(DeletePaths {
        paths: paths.iter().map(|p| p.to_string()).collect(),
        acknowledge_warning: false,
    })
}

fn envelope(command: &ActCommand) -> Value {
    serde_json::to_value(ElevatedEnvelope {
        version: REQUEST_VERSION,
        kind: ElevatedKind::Action,
        created_at_ms: NOW - 1_000,
        requested_by: RequestedBy {
            sid: SID.into(),
            pid: 42,
        },
        body: ActionBody {
            watch: WatchToken("fedcba9876543210fedcba9876543210".into()),
            command: command.clone(),
        },
    })
    .unwrap()
}

/// A request file in a plausible location with its approved digest.
struct Staged {
    files: Files,
    args: Vec<String>,
}

fn stage(value: &Value) -> Staged {
    let bytes = serde_json::to_vec(value).unwrap();
    let path = format!(r"C:\Windows\Temp\{}", request_file_name());
    let args = vec![
        "--request".into(),
        path.clone(),
        "--digest".into(),
        digest_of(&bytes),
    ];
    let mut files = Files::default();
    files.0.insert(PathBuf::from(path), bytes);
    Staged { files, args }
}

struct Run {
    exit: HelperExit,
    sent: Vec<ActRequest>,
    audit: AuditEntry,
}

async fn run_with(
    reader: &dyn RequestReader,
    args: &[String],
    answer: Answer,
    elevated: bool,
) -> Run {
    let agent = FakeAgent::new(answer);
    let lines = Lines::default();
    let policy = policy();
    let exit = ActionHelper {
        elevated,
        account: Some("S-1-5-21-1-2-3-500".into()),
        now_ms: NOW,
        reader,
        policy: &policy,
        client: &agent,
        audit: &lines,
        submit_limit: SUBMIT_LIMIT,
    }
    .run(args)
    .await;
    Run {
        exit,
        sent: agent.sent(),
        audit: lines.only(),
    }
}

async fn run_value(value: &Value, answer: Answer) -> Run {
    let staged = stage(value);
    run_with(&staged.files, &staged.args, answer, true).await
}

async fn run_command(command: &ActCommand, answer: Answer) -> Run {
    run_value(&envelope(command), answer).await
}

fn assert_refused(run: &Run, exit: HelperExit) {
    assert_eq!(run.exit, exit, "{:?}", run.audit);
    assert!(run.sent.is_empty(), "nothing reaches the agent");
    assert_eq!(run.audit.exit_code, exit.code());
}

#[tokio::test]
async fn an_unelevated_helper_reads_nothing_and_exits_10() {
    let args = stage(&envelope(&delete(&[r"D:\a"]))).args;
    let run = run_with(&Unreachable, &args, Answer::Job, false).await;
    assert_refused(&run, HelperExit::NotElevated);
    assert_eq!(run.audit.outcome, "not_elevated");
}

#[tokio::test]
async fn every_bad_argument_is_refused_before_the_filesystem() {
    let leaf = request_file_name();
    let digest = "a".repeat(64);
    let path = |p: String| vec!["--request".into(), p, "--digest".into(), digest.clone()];
    let mut cases: Vec<Vec<String>> = [
        format!(r"Temp\{leaf}"),
        format!(r"\Temp\{leaf}"),
        format!(r"C:{leaf}"),
        format!(r"\\server\share\{leaf}"),
        format!(r"\\?\C:\Temp\{leaf}"),
        format!(r"\\.\C:\Temp\{leaf}"),
        format!(r"C:\Temp\x:stream\{leaf}"),
        format!(r"C:\Temp\{leaf}:stream"),
        format!(r"C:\Temp\..\{leaf}"),
        format!(r"C:\Temp\.\{leaf}"),
        format!(r"C:\Temp\\{leaf}"),
        format!("C:/Temp/{leaf}"),
        format!("C:\\Te\nmp\\{leaf}"),
        r"C:\Temp\arcane-uplink-elevated-0123456789ABCDEF0123456789ABCDEF.json".into(),
        r"C:\Temp\arcane-uplink-elevated-0123456789abcdef.json".into(),
        r"C:\Temp\request.json".into(),
        r"C:\Temp\".into(),
        String::new(),
    ]
    .into_iter()
    .map(path)
    .collect();
    let good = format!(r"C:\Temp\{leaf}");
    cases.extend([
        vec!["--request".into(), good.clone()],
        vec!["--digest".into(), digest.clone()],
        vec![
            "--request".into(),
            good.clone(),
            "--digest".into(),
            "A".repeat(64),
        ],
        vec![
            "--request".into(),
            good.clone(),
            "--digest".into(),
            "a".repeat(63),
        ],
        vec![
            "--request".into(),
            good.clone(),
            "--request".into(),
            good.clone(),
            "--digest".into(),
            digest.clone(),
        ],
        vec![
            "--request".into(),
            good.clone(),
            "--digest".into(),
            digest.clone(),
            "--extra".into(),
        ],
        vec!["--request".into(), good, "--digest".into()],
        Vec::new(),
    ]);
    for args in cases {
        let run = run_with(&Unreachable, &args, Answer::Job, true).await;
        assert_refused(&run, HelperExit::Refused);
    }
}

#[tokio::test]
async fn a_file_that_does_not_match_the_digest_is_refused() {
    let mut staged = stage(&envelope(&delete(&[r"D:\a"])));
    for bytes in staged.files.0.values_mut() {
        bytes.push(b' ');
    }
    let run = run_with(&staged.files, &staged.args, Answer::Job, true).await;
    assert_refused(&run, HelperExit::Refused);
    assert_eq!(run.audit.outcome, "refused digest_mismatch");
}

#[tokio::test]
async fn malformed_envelopes_are_refused() {
    let command = delete(&[r"D:\a"]);
    let mut unknown = envelope(&command);
    unknown["extra"] = json!(1);
    let mut version = envelope(&command);
    version["version"] = json!(2);
    let mut kind = envelope(&command);
    kind["kind"] = json!("volume_scan");
    let mut future = envelope(&command);
    future["created_at_ms"] = json!(NOW + 6_000);
    let mut no_body = envelope(&command);
    no_body.as_object_mut().unwrap().remove("body");
    let mut bad_sid = envelope(&command);
    bad_sid["requested_by"]["sid"] = json!("S-1-5-21-1 extra");
    let mut bad_token = envelope(&command);
    bad_token["body"]["watch"] = json!("short");
    let mut body_extra = envelope(&command);
    body_extra["body"]["extra"] = json!(true);
    let mut far_future = envelope(&command);
    far_future["created_at_ms"] = json!(i64::MAX);
    for (value, label) in [
        (unknown, "refused malformed"),
        (version, "refused unsupported_version"),
        (kind, "refused wrong_kind"),
        (future, "refused from_the_future"),
        (no_body, "refused malformed"),
        (bad_sid, "refused bad_envelope"),
        (bad_token, "refused bad_envelope"),
        (body_extra, "refused malformed"),
        (far_future, "refused from_the_future"),
    ] {
        let run = run_value(&value, Answer::Job).await;
        assert_refused(&run, HelperExit::Refused);
        assert_eq!(run.audit.outcome, label);
    }
}

#[tokio::test]
async fn a_request_left_waiting_too_long_expires() {
    let mut old = envelope(&delete(&[r"D:\a"]));
    old["created_at_ms"] = json!(NOW - 121_000);
    let run = run_value(&old, Answer::Job).await;
    assert_refused(&run, HelperExit::Expired);
    assert_eq!(run.audit.outcome, "expired expired");

    let mut ancient = envelope(&delete(&[r"D:\a"]));
    ancient["created_at_ms"] = json!(i64::MIN);
    assert_refused(&run_value(&ancient, Answer::Job).await, HelperExit::Expired);

    let mut fresh = envelope(&delete(&[r"D:\a"]));
    fresh["created_at_ms"] = json!(NOW - 119_000);
    assert_eq!(
        run_value(&fresh, Answer::Job).await.exit,
        HelperExit::Submitted
    );
}

#[tokio::test]
async fn commands_outside_the_windows_surface_are_refused() {
    let graceful = ActCommand::KillProcess(KillProcess {
        target: ProcessTarget {
            pid: 1234,
            start: ProcessStart::NativeTicks(1),
            name: "app.exe".into(),
            exe_path: None,
        },
        mode: KillMode::Graceful,
        acknowledge_warning: false,
    });
    for command in [ActCommand::ListDeletedOpenFiles, graceful] {
        let run = run_command(&command, Answer::Job).await;
        assert_refused(&run, HelperExit::Refused);
        assert_eq!(run.audit.outcome, "refused not_allowed");
    }
}

#[tokio::test]
async fn limits_and_the_safety_policy_are_checked_before_submission() {
    let too_many: Vec<String> = (0..=MAX_PATHS).map(|i| format!(r"D:\f{i}")).collect();
    let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
    let denied_service = ActCommand::ForceDelete(ForceDelete {
        paths: vec![r"D:\a".into()],
        terminate: Vec::new(),
        stop_services: vec!["RpcSs".into()],
        fallback: Default::default(),
        acknowledge_warning: true,
    });
    for (command, label) in [
        (delete(&too_many), "refused policy TooMany"),
        (
            delete(&[r"C:\Windows\System32\drivers"]),
            "refused policy Protected",
        ),
        (denied_service, "refused policy Protected"),
        (
            delete(&[r"C:\Program Files\Some App"]),
            "refused policy NeedsAcknowledgement",
        ),
    ] {
        let run = run_command(&command, Answer::Job).await;
        assert_refused(&run, HelperExit::Refused);
        assert_eq!(run.audit.outcome, label);
    }
    let acknowledged = ActCommand::DeletePaths(DeletePaths {
        paths: vec![r"C:\Program Files\Some App".into()],
        acknowledge_warning: true,
    });
    assert_eq!(
        run_command(&acknowledged, Answer::Job).await.exit,
        HelperExit::Submitted
    );
}

#[tokio::test]
async fn the_submitted_request_carries_the_token_and_the_declared_caller() {
    let command = ActCommand::MeasureTree(MeasureTree {
        path: r"C:\Windows".into(),
        depth: 2,
        top_files: 10,
    });
    let run = run_command(&command, Answer::Job).await;
    assert_eq!(run.exit, HelperExit::Submitted);
    let [sent] = run.sent.as_slice() else {
        panic!("exactly one request: {:?}", run.sent);
    };
    assert_eq!(sent.command, command);
    assert_eq!(
        sent.watch.as_ref().map(WatchToken::expose),
        Some("fedcba9876543210fedcba9876543210")
    );
    assert_eq!(
        sent.origin,
        ActOrigin::UacHelper {
            requested_by: Some(SID.into())
        }
    );
    assert_eq!(run.audit.outcome, "submitted");
    assert_eq!(
        run.audit.job_id.as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(run.audit.requested_by.as_deref(), Some(SID));
    assert_eq!(run.audit.command_kind.as_deref(), Some("MeasureTree"));
    assert_eq!(run.audit.targets, Some(1));
    assert_eq!(
        run.audit.elevated_account.as_deref(),
        Some("S-1-5-21-1-2-3-500")
    );
}

#[tokio::test]
async fn unknown_command_fields_are_dropped_not_forwarded() {
    let command = delete(&[r"D:\a"]);
    let mut value = envelope(&command);
    value["body"]["command"]["DeletePaths"]["recycle"] = json!(true);
    let run = run_value(&value, Answer::Job).await;
    assert_eq!(run.exit, HelperExit::Submitted);
    assert_eq!(run.sent[0].command, command);
    let encoded = serde_json::to_string(&run.sent[0].command).unwrap();
    assert!(!encoded.contains("recycle"), "{encoded}");
}

#[tokio::test]
async fn agent_answers_map_to_exit_codes() {
    let command = delete(&[r"D:\a"]);
    for (answer, exit) in [
        (Answer::Job, HelperExit::Submitted),
        (Answer::Refused, HelperExit::ServiceRefused),
        (Answer::Unreachable, HelperExit::ServiceUnreachable),
        (Answer::Ack, HelperExit::Failed),
    ] {
        let run = run_command(&command, answer).await;
        assert_eq!(run.exit, exit);
        assert_eq!(run.sent.len(), 1);
        assert_eq!(run.audit.exit_code, exit.code());
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_answers_ends_the_helper() {
    let run = run_command(&delete(&[r"D:\a"]), Answer::Never).await;
    assert_eq!(run.exit, HelperExit::Failed);
    assert_eq!(run.sent.len(), 1);
}

#[tokio::test]
async fn audit_lines_never_carry_paths() {
    let secret = r"D:\private\tax return.pdf";
    for command in [
        delete(&[secret]),
        delete(&[r"C:\Windows\System32\drivers"]),
        ActCommand::ListDeletedOpenFiles,
    ] {
        let run = run_command(&command, Answer::Job).await;
        let line = run.audit.line("t", 1);
        assert!(!line.contains("private") && !line.contains(r":\"), "{line}");
    }
}

#[test]
fn allowed_commands_match_the_windows_act_surface() {
    assert!(!allowed(&ActCommand::ListDeletedOpenFiles));
    assert!(allowed(&delete(&[r"D:\a"])));
    assert!(is_sid(SID));
    for bad in ["S-1-", "S-1-5-", "s-1-5-21", "S-1-5-21-x", "S-1-5-21-1\n"] {
        assert!(!is_sid(bad), "{bad}");
    }
    assert!(!is_sid(&format!("S-1-{}", "1-".repeat(100))));
}

#[cfg(windows)]
mod on_disk {
    use super::*;
    use crate::elevated::request::FileRequestReader;
    use uplink_proto::elevated::MAX_REQUEST_BYTES;

    fn write(dir: &Path, bytes: &[u8]) -> (PathBuf, Vec<String>) {
        let path = dir.join(request_file_name());
        std::fs::write(&path, bytes).unwrap();
        let args = vec![
            "--request".into(),
            path.to_str().unwrap().into(),
            "--digest".into(),
            digest_of(bytes),
        ];
        (path, args)
    }

    #[tokio::test]
    async fn the_request_file_is_left_untouched_whatever_the_outcome() {
        let dir = tempfile::tempdir().unwrap();
        for (command, answer) in [
            (delete(&[r"D:\a"]), Answer::Job),
            (delete(&[r"C:\Windows\System32\drivers"]), Answer::Job),
            (delete(&[r"D:\a"]), Answer::Refused),
        ] {
            let bytes = serde_json::to_vec(&envelope(&command)).unwrap();
            let (path, args) = write(dir.path(), &bytes);
            run_with(&FileRequestReader, &args, answer, true).await;
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn the_reader_refuses_folders_and_oversize_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(request_file_name());
        std::fs::create_dir(&folder).unwrap();
        assert!(FileRequestReader.read(&folder).is_err());
        let big = dir.path().join(request_file_name());
        std::fs::write(&big, vec![b' '; MAX_REQUEST_BYTES as usize + 1]).unwrap();
        assert_eq!(FileRequestReader.read(&big), Err(RequestError::TooLarge));
        let small = dir.path().join(request_file_name());
        std::fs::write(&small, b"{}").unwrap();
        assert_eq!(FileRequestReader.read(&small).unwrap(), b"{}");
    }
}
