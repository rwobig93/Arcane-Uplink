//! `uplink-agent elevated-consent` - performs exactly one user-approved,
//! allow-listed action with the elevated token the UAC prompt just granted,
//! then exits.
//!
//! No daemon, no queue, no reuse: one process, one action, one exit code. The
//! app learns what happened from that exit code alone (see [`ExitCodes`]), so
//! nothing the helper writes after the fact can change the outcome the user
//! is shown.

use std::path::Path;
use std::time::Duration;

use uplink_proto::client::{ClientError, Connection, ConnectionConfig};
use uplink_proto::reachability;
use uplink_proto::transport::{
    Endpoint, PlatformTransport, ServerTrust, Transport, TransportOptions,
};

use super::audit::{AuditEntry, ConsentAudit};
use super::request::{load_request, validate_request_path, ApprovedAction, RequestError};

/// Exit codes, the helper's entire result channel to the app.
///
/// Distinct values for every outcome the UI must report honestly: approved
/// and performed, the request refused before anything ran, the agent not
/// reachable, and the agent refusing the command it was sent. A cancelled or
/// denied UAC prompt never starts the process at all, so it has no code here
/// - the app sees `ERROR_CANCELLED` from `ShellExecuteExW` instead.
pub struct ExitCodes;

impl ExitCodes {
    /// The agent accepted the action.
    pub const OK: u8 = 0;
    /// The process is not actually elevated (defence in depth; the agent's
    /// own `ConsentGate` would refuse it anyway).
    pub const NOT_ELEVATED: u8 = 10;
    /// The request was refused before anything was sent: wrong digest, bad
    /// payload, expired, or not on the allow-list.
    pub const REQUEST_REFUSED: u8 = 11;
    /// The agent could not be reached.
    pub const AGENT_UNREACHABLE: u8 = 12;
    /// The agent was reached and refused the command.
    pub const COMMAND_REJECTED: u8 = 13;
    /// Anything else went wrong inside the helper.
    pub const HELPER_FAILED: u8 = 14;
    /// This platform has no in-the-moment consent flow (everything except
    /// Windows - Linux already prompts per request through polkit).
    pub const UNSUPPORTED_PLATFORM: u8 = 15;
    /// The request was still valid but no longer fresh: more than
    /// `MAX_REQUEST_AGE_MS` passed between the app minting it and the user
    /// approving the prompt. Distinct from [`Self::REQUEST_REFUSED`] so a
    /// slow human is not told the helper rejected them on security grounds -
    /// the honest answer is "try again".
    pub const REQUEST_EXPIRED: u8 = 16;
}

/// What performing an approved action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchOutcome {
    Performed,
    /// The agent replied with a refusal (`reason` is the agent's own text,
    /// which by contract carries no caller input - see `consent.rs`).
    Rejected(String),
    Unreachable(String),
    Failed(String),
}

impl DispatchOutcome {
    /// The helper's exit code for this outcome, plus the audit line's
    /// outcome text. Only [`Self::Performed`] maps to [`ExitCodes::OK`].
    pub fn exit_code_and_audit_text(&self) -> (u8, String) {
        match self {
            Self::Performed => (ExitCodes::OK, "performed".to_string()),
            Self::Rejected(reason) => (
                ExitCodes::COMMAND_REJECTED,
                format!("the agent refused it: {reason}"),
            ),
            Self::Unreachable(reason) => (
                ExitCodes::AGENT_UNREACHABLE,
                format!("the agent was unreachable: {reason}"),
            ),
            Self::Failed(reason) => (ExitCodes::HELPER_FAILED, format!("failed: {reason}")),
        }
    }
}

/// How an approved action is carried out. A seam so the helper's refusal,
/// audit and exit-code behaviour is testable without a running agent or an
/// elevated process.
pub trait ActionDispatch {
    fn perform(&self, action: &ApprovedAction) -> DispatchOutcome;
}

/// The real dispatcher: one short-lived, elevated IPC connection to the
/// agent, one request, then the process exits. This connection is the whole
/// point of the helper - `ConsentGate::check` reads the *connecting client's*
/// impersonated token, and this process has the one the user just approved.
pub struct AgentDispatch {
    endpoint: Endpoint,
    trust: ServerTrust,
}

impl Default for AgentDispatch {
    fn default() -> Self {
        Self {
            endpoint: default_endpoint(),
            // Mirrors `ui/src-tauri/src/ipc/mod.rs::server_trust` so a debug
            // build can talk to a console-mode agent run as the developer's
            // own user; release builds require a privileged server.
            trust: if cfg!(debug_assertions) {
                ServerTrust::PrivilegedOrCurrentUser
            } else {
                ServerTrust::Privileged
            },
        }
    }
}

/// Debug builds only, matching the UI's own override, so a developer can
/// point both at a console-mode agent.
fn default_endpoint() -> Endpoint {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("ARCANE_UPLINK_ENDPOINT") {
        return Endpoint::new(path);
    }
    Endpoint::platform_default()
}

impl ActionDispatch for AgentDispatch {
    fn perform(&self, action: &ApprovedAction) -> DispatchOutcome {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => return DispatchOutcome::Failed(error.to_string()),
        };
        runtime.block_on(self.send(action))
    }
}

impl AgentDispatch {
    async fn send(&self, action: &ApprovedAction) -> DispatchOutcome {
        let transport = PlatformTransport::new(TransportOptions {
            server_trust: self.trust,
            unix_socket_group: None,
        });
        let stream = match transport.connect(&self.endpoint).await {
            Ok(stream) => stream,
            Err(error) => return DispatchOutcome::Unreachable(error.to_string()),
        };
        let config = ConnectionConfig {
            client_name: "uplink-agent elevated-consent".to_string(),
            request_timeout: Duration::from_secs(60),
            ..ConnectionConfig::default()
        };
        let connection = match Connection::establish(stream, &config).await {
            Ok(connection) => connection,
            Err(error) => return DispatchOutcome::Unreachable(error.to_string()),
        };
        let ApprovedAction::Reachability(command) = action;
        match connection
            .request(&reachability::Command::Configure(command.clone()))
            .await
        {
            Ok(_) => DispatchOutcome::Performed,
            Err(ClientError::Remote(remote)) => {
                DispatchOutcome::Rejected(format!("{}: {}", remote.code, remote.message))
            }
            Err(ClientError::NotConnected) | Err(ClientError::Disconnected) => {
                DispatchOutcome::Unreachable("the agent closed the connection".to_string())
            }
            Err(error) => DispatchOutcome::Failed(error.to_string()),
        }
    }
}

/// The helper, with its three environment dependencies injected so every
/// branch below is testable off an elevated Windows session.
pub struct ElevatedHelper<'a, D: ActionDispatch> {
    audit: &'a ConsentAudit,
    dispatch: D,
    /// Whether this process is genuinely elevated
    /// (`elevation::is_process_elevated` in production).
    is_elevated: Box<dyn Fn() -> anyhow::Result<bool> + 'a>,
    /// Unix milliseconds, for the request's freshness window.
    now_ms: u64,
}

impl<'a, D: ActionDispatch> ElevatedHelper<'a, D> {
    pub fn new(
        audit: &'a ConsentAudit,
        dispatch: D,
        is_elevated: impl Fn() -> anyhow::Result<bool> + 'a,
        now_ms: u64,
    ) -> Self {
        Self {
            audit,
            dispatch,
            is_elevated: Box::new(is_elevated),
            now_ms,
        }
    }

    /// Reads, validates and performs the single request at `request_path`,
    /// returning the process exit code.
    ///
    /// `request_path` is vetted by [`validate_request_path`] **before any
    /// filesystem operation touches it**, because the helper's arguments are
    /// an input surface of their own: they arrive on the command line of a
    /// process the user has just elevated, so an unvetted stat, read or
    /// delete here runs with the administrator token.
    ///
    /// A request file that passed every check is deleted once it has been
    /// read, so one approval can never be replayed from a leftover file. It
    /// is deliberately *not* deleted on a failure path: the app's own
    /// `RequestFile::drop` removes it on every exit from the launch
    /// (`ui/src-tauri/src/elevation/mod.rs`), so nothing leaks, and the
    /// helper never destroys a file it has not first recognised as its own.
    pub fn run(&self, request_path: &Path, digest: &str) -> u8 {
        if let Err(error) = validate_request_path(request_path) {
            return self.refuse(error);
        }
        match (self.is_elevated)() {
            Ok(true) => {}
            Ok(false) => {
                // Safe to remove now the path has been vetted: it carries the
                // user's intent and has no further use.
                let _ = std::fs::remove_file(request_path);
                self.audit.record(AuditEntry::refused(
                    "refused: the helper process is not elevated",
                ));
                return ExitCodes::NOT_ELEVATED;
            }
            Err(error) => {
                let _ = std::fs::remove_file(request_path);
                self.audit
                    .record(AuditEntry::refused(&format!("refused: {error}")));
                return ExitCodes::NOT_ELEVATED;
            }
        }

        let request = match load_request(request_path, digest) {
            // Single use: consumed only once the bytes are known to be the
            // ones the approved launch fixed a digest over.
            Ok(request) => {
                let _ = std::fs::remove_file(request_path);
                request
            }
            Err(error) => return self.refuse(error),
        };
        let action = match request.approve(self.now_ms) {
            Ok(action) => action,
            Err(error) => return self.refuse(error),
        };

        let detail = action.audit_detail();
        let outcome = self.dispatch.perform(&action);
        let (code, text) = outcome.exit_code_and_audit_text();
        self.audit.record(AuditEntry {
            pillar: action.pillar(),
            command: action.command_name(),
            detail: &detail,
            outcome: &text,
        });
        code
    }

    /// Audits a refusal and maps it to an exit code.
    ///
    /// Expiry gets its own code: it is the one `RequestError` a well-behaved
    /// user reaches by being slow rather than by anything being wrong, and
    /// reporting it as a security refusal would be dishonest.
    fn refuse(&self, error: RequestError) -> u8 {
        let (code, label) = match error {
            RequestError::Expired => (ExitCodes::REQUEST_EXPIRED, "expired"),
            _ => (ExitCodes::REQUEST_REFUSED, "refused"),
        };
        self.audit
            .record(AuditEntry::refused(&format!("{label}: {error}")));
        code
    }
}

/// `main`'s entry point for the `elevated-consent` subcommand.
///
/// Windows only. On Linux the `Configure` tier already costs a polkit
/// `auth_admin` check evaluated per request and `ConsentGate::check` allows
/// unconditionally for a Unix peer, so a second, differently shaped prompt
/// would re-introduce the asymmetry review finding F4 closed - in the other
/// direction. There is nothing for this helper to add there, so it refuses to
/// run rather than becoming an unused root execution path.
pub fn run_main(request_path: &Path, digest: &str) -> u8 {
    if !cfg!(windows) {
        eprintln!(
            "uplink-agent: elevated-consent is a Windows-only flow; on Linux the Configure tier \
             already prompts per request through polkit"
        );
        return ExitCodes::UNSUPPORTED_PLATFORM;
    }
    let audit = ConsentAudit::production();
    let helper = ElevatedHelper::new(
        &audit,
        AgentDispatch::default(),
        crate::elevation::is_process_elevated,
        now_ms(),
    );
    helper.run(request_path, digest)
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consent::request::{digest_of, ElevatedRequest};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use uplink_proto::reachability::{ConfigureCommand, Target};

    const NOW: u64 = 1_800_000_000_000;

    #[derive(Default)]
    struct RecordingDispatch {
        outcome: Option<DispatchOutcome>,
        seen: RefCell<Vec<ApprovedAction>>,
    }

    impl RecordingDispatch {
        fn with(outcome: DispatchOutcome) -> Self {
            Self {
                outcome: Some(outcome),
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl ActionDispatch for &RecordingDispatch {
        fn perform(&self, action: &ApprovedAction) -> DispatchOutcome {
            self.seen.borrow_mut().push(action.clone());
            self.outcome
                .clone()
                .unwrap_or_else(|| panic!("the dispatcher must not be reached"))
        }
    }

    fn upsert_request() -> Vec<u8> {
        let command = serde_json::to_value(uplink_proto::reachability::Command::Configure(
            ConfigureCommand::UpsertTarget(Target::new("t1", "example.internal")),
        ))
        .expect("serialises");
        serde_json::to_vec(&ElevatedRequest::new("reachability", command, NOW)).expect("serialises")
    }

    /// Writes a file with the same `<32 hex>.json` leaf the app's
    /// `RequestFile::create` mints, which is the only shape the helper will
    /// operate on at all.
    fn write(dir: &Path, bytes: &[u8]) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = dir.join(format!(
            "{:032x}.json",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, bytes).expect("write");
        path
    }

    /// Item 20-13: the helper performs nothing. A genuine, correctly digested
    /// `UpsertTarget` request - the one command it used to perform - is
    /// consumed (it was recognised as the approved file) and then refused by
    /// the empty allow-list, without the dispatcher ever being reached.
    #[test]
    fn a_genuine_request_is_consumed_and_refused_and_nothing_is_performed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default(); // panics if reached
        let bytes = upsert_request();
        let path = write(temp.path(), &bytes);

        let code =
            ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&path, &digest_of(&bytes));

        assert_eq!(code, ExitCodes::REQUEST_REFUSED);
        assert!(dispatch.seen.borrow().is_empty());
        assert!(!path.exists(), "the single-use request file must be gone");
        let log = std::fs::read_to_string(audit.path()).expect("audit");
        assert!(log.contains("allow-list"), "{log}");
        assert!(!log.contains(r#"outcome="performed""#), "{log}");

        // And a second run over the same arguments has nothing to act on.
        let again = RecordingDispatch::with(DispatchOutcome::Performed);
        assert_eq!(
            ElevatedHelper::new(&audit, &again, || Ok(true), NOW).run(&path, &digest_of(&bytes)),
            ExitCodes::REQUEST_REFUSED
        );
        assert!(again.seen.borrow().is_empty());
    }

    /// The delete is the dangerous operation, so it happens only for a file
    /// the helper has positively recognised as the one the user approved. A
    /// digest mismatch means these bytes are *not* that file - possibly
    /// because they never were - so the helper leaves them alone and lets
    /// the app's own `RequestFile::drop` clean up.
    #[test]
    fn a_digest_mismatch_leaves_the_file_where_it_was() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let path = write(temp.path(), &upsert_request());
        let other = digest_of(b"some other bytes entirely");

        let code = ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&path, &other);

        assert_eq!(code, ExitCodes::REQUEST_REFUSED);
        assert!(path.is_file(), "a refused request must not be deleted");
        assert!(dispatch.seen.borrow().is_empty());
    }

    /// A request that aged out between minting and approval is a slow human,
    /// not an attack, and must be reported as its own thing so the app can
    /// say "try again" instead of quoting the security refusal copy.
    #[test]
    fn an_expired_request_reports_expiry_not_a_security_refusal() {
        use crate::consent::request::MAX_REQUEST_AGE_MS;
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let bytes = upsert_request();
        let path = write(temp.path(), &bytes);

        let code =
            ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW + MAX_REQUEST_AGE_MS + 1)
                .run(&path, &digest_of(&bytes));

        assert_eq!(code, ExitCodes::REQUEST_EXPIRED);
        assert_ne!(
            code,
            ExitCodes::REQUEST_REFUSED,
            "expiry must not be reported as a refusal"
        );
        assert!(dispatch.seen.borrow().is_empty());
        let log = std::fs::read_to_string(audit.path()).expect("audit");
        assert!(log.contains(r#"outcome="expired:"#), "{log}");
    }

    /// **The property that makes the request-passing mechanism sound.** The
    /// digest is fixed on the elevated child's command line when the user
    /// approves the launch; the file is read afterwards. Swapping the file's
    /// contents in that window - which any local process may do - must not
    /// change what is performed.
    #[test]
    fn a_request_substituted_after_approval_is_refused_and_nothing_is_performed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default(); // panics if reached
        let approved = upsert_request();
        let digest = digest_of(&approved);

        // The user approved `approved`; an attacker rewrites the file before
        // the elevated helper opens it.
        let substituted = serde_json::to_vec(&ElevatedRequest::new(
            "reachability",
            serde_json::to_value(uplink_proto::reachability::Command::Configure(
                ConfigureCommand::UpsertTarget(Target::new("t1", "victim.example")),
            ))
            .expect("serialises"),
            NOW,
        ))
        .expect("serialises");
        assert_ne!(approved, substituted);
        let path = write(temp.path(), &substituted);

        let code = ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&path, &digest);

        assert_eq!(code, ExitCodes::REQUEST_REFUSED);
        assert!(dispatch.seen.borrow().is_empty());
        let log = std::fs::read_to_string(audit.path()).expect("audit");
        assert!(log.contains("does not match the digest"), "{log}");
    }

    /// The same window, used to truncate rather than replace: still refused,
    /// and re-running over the file that is left behind is refused again -
    /// the digest, not the deletion, is what makes a substituted or damaged
    /// request unusable.
    #[test]
    fn a_truncated_file_is_refused_and_an_approval_cannot_be_replayed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let bytes = upsert_request();
        let digest = digest_of(&bytes);
        let path = write(temp.path(), &bytes[..bytes.len() - 1]);
        assert_eq!(
            ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&path, &digest),
            ExitCodes::REQUEST_REFUSED
        );

        // A second run over the still-damaged request is refused identically.
        let performing = RecordingDispatch::with(DispatchOutcome::Performed);
        assert_eq!(
            ElevatedHelper::new(&audit, &performing, || Ok(true), NOW).run(&path, &digest),
            ExitCodes::REQUEST_REFUSED
        );
        assert!(performing.seen.borrow().is_empty());
    }

    #[test]
    fn an_unelevated_helper_performs_nothing() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let bytes = upsert_request();
        let path = write(temp.path(), &bytes);

        assert_eq!(
            ElevatedHelper::new(&audit, &dispatch, || Ok(false), NOW)
                .run(&path, &digest_of(&bytes)),
            ExitCodes::NOT_ELEVATED
        );
        assert!(dispatch.seen.borrow().is_empty());

        // A failing elevation probe is not treated as "elevated".
        let path = write(temp.path(), &bytes);
        assert_eq!(
            ElevatedHelper::new(&audit, &dispatch, || anyhow::bail!("probe failed"), NOW)
                .run(&path, &digest_of(&bytes)),
            ExitCodes::NOT_ELEVATED
        );
        assert!(dispatch.seen.borrow().is_empty());
    }

    #[test]
    fn a_command_outside_the_allow_list_never_reaches_the_dispatcher() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let bytes = serde_json::to_vec(&ElevatedRequest::new(
            "reachability",
            serde_json::to_value(uplink_proto::reachability::Command::Configure(
                ConfigureCommand::RunNow {
                    target_id: "t1".into(),
                },
            ))
            .expect("serialises"),
            NOW,
        ))
        .expect("serialises");
        let path = write(temp.path(), &bytes);

        assert_eq!(
            ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&path, &digest_of(&bytes)),
            ExitCodes::REQUEST_REFUSED
        );
        assert!(dispatch.seen.borrow().is_empty());
        let log = std::fs::read_to_string(audit.path()).expect("audit");
        assert!(log.contains("allow-list"), "{log}");
    }

    /// Exercised on the mapping directly: with an empty allow-list no request
    /// reaches the dispatcher end to end (item 20-13).
    #[test]
    fn agent_outcomes_map_to_distinct_exit_codes() {
        for (outcome, expected) in [
            (DispatchOutcome::Performed, ExitCodes::OK),
            (
                DispatchOutcome::Rejected("PermissionDenied: nope".into()),
                ExitCodes::COMMAND_REJECTED,
            ),
            (
                DispatchOutcome::Unreachable("no pipe".into()),
                ExitCodes::AGENT_UNREACHABLE,
            ),
            (
                DispatchOutcome::Failed("boom".into()),
                ExitCodes::HELPER_FAILED,
            ),
        ] {
            assert_eq!(
                outcome.exit_code_and_audit_text().0,
                expected,
                "{outcome:?}"
            );
        }
    }

    /// **The H1 regression test.** The `--request` argument is an input
    /// surface of its own, separate from the payload: it arrives on the
    /// command line of a process the user just elevated. A path that is not
    /// one of the app's own single-use request files must be refused before
    /// the helper opens, reads, stats or *deletes* anything - otherwise
    /// approving the prompt hands an attacker an arbitrary file delete with
    /// the administrator token.
    #[test]
    fn a_path_outside_the_single_use_name_shape_is_refused_and_never_deleted() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let victim = temp.path().join("payroll.xlsx");
        std::fs::write(&victim, b"not a request").expect("write");

        let code = ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&victim, "0");

        assert_eq!(code, ExitCodes::REQUEST_REFUSED);
        assert!(
            victim.is_file(),
            "an elevated helper must not delete a file it was pointed at"
        );
        assert!(dispatch.seen.borrow().is_empty());
        // The refusal is auditable and names the leaf that was supplied.
        let log = std::fs::read_to_string(audit.path()).expect("audit");
        assert!(log.contains("payroll.xlsx"), "{log}");

        // Every near miss too - a valid digest, a hex stem of the wrong
        // length, a hex stem with the wrong extension - and on the
        // not-elevated paths, which delete as well.
        let valid = upsert_request();
        let digest = digest_of(&valid);
        let wrong_extension = format!("{}.txt", "a".repeat(32));
        for name in ["payroll.xlsx", "0123456789abcdef.json", &wrong_extension] {
            let path = temp.path().join(name);
            std::fs::write(&path, &valid).expect("write");
            for elevated in [true, false] {
                assert_eq!(
                    ElevatedHelper::new(&audit, &dispatch, move || Ok(elevated), NOW)
                        .run(&path, &digest),
                    ExitCodes::REQUEST_REFUSED,
                    "{name} must be refused for its shape, before the elevation check"
                );
                assert!(path.is_file(), "{name} must survive");
            }
        }
    }

    #[test]
    fn a_missing_file_or_bad_digest_string_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path());
        let dispatch = RecordingDispatch::default();
        let bytes = upsert_request();
        let path = write(temp.path(), &bytes);

        assert_eq!(
            ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW).run(&path, "not-a-digest"),
            ExitCodes::REQUEST_REFUSED
        );
        // Correctly shaped, so it gets past the name check and is refused
        // for the reason this case is about: there is no such file.
        let absent = temp.path().join(format!("{}.json", "f".repeat(32)));
        assert!(!absent.exists());
        assert!(matches!(
            crate::consent::request::load_request(&absent, &digest_of(&bytes)),
            Err(RequestError::Unreadable(_))
        ));
        assert_eq!(
            ElevatedHelper::new(&audit, &dispatch, || Ok(true), NOW)
                .run(&absent, &digest_of(&bytes)),
            ExitCodes::REQUEST_REFUSED
        );
        assert!(dispatch.seen.borrow().is_empty());
    }
}
