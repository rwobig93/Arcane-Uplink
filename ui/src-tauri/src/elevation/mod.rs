//! In-the-moment elevation consent, app side (item 19-8).
//!
//! `ConsentGate::check` (`crates/uplink-collectors/src/reachability/consent.rs`,
//! review finding F4) requires the *connecting client's* impersonated token to
//! be SYSTEM or an elevated administrator for every `Egress`-classified
//! `Configure` command. That token belongs to whichever process opened the
//! named pipe - this app - so nothing about the agent's own privileges can
//! satisfy it, and a connection cannot be elevated after it is made. Before
//! this item the only remedy was to relaunch the whole app elevated.
//!
//! So: when an action is refused for exactly that reason, the app offers to
//! ask Windows to launch `uplink-agent elevated-consent` elevated. The UAC
//! prompt is the user's consent; the elevated helper performs the one
//! allow-listed action with its own (elevated) token and exits. One prompt,
//! one action, nothing cached - Linux keeps its per-request polkit prompt and
//! never sees this flow.
//!
//! # How the request reaches the helper
//!
//! [`build_request`] serialises the request, [`RequestFile`] writes it into a
//! single-use file in this user's temp directory, and the **sha256 of those
//! exact bytes** goes on the elevated child's command line. The kernel copies
//! that command line into the new process when the AppInfo service creates
//! it, after the user approves; a medium integrity process cannot then read
//! or rewrite a high integrity process's command line. So the digest is fixed
//! at approval and the helper performs the request only if the file still
//! hashes to it.
//!
//! That is what closes the time-of-check-to-time-of-use hole: another local
//! process may overwrite or delete the file in the window between the prompt
//! and the helper's read - the per-user directory does not prevent that,
//! since a same-user process can write there - but it cannot make the helper
//! act on the substituted contents. The digest is not a secret, so nothing
//! sensitive (a service check URL, say - review finding F5) is placed on a
//! command line where process-creation telemetry would capture it.
//!
//! # Trust
//!
//! [`HOST_ALLOWED_COMMANDS`] below is a **user-experience filter only**: it
//! avoids raising a UAC prompt for something that could never succeed. The
//! authoritative allow-list is `consent::request::ALLOWED_COMMANDS` inside
//! the elevated helper, which re-derives the command name from the decoded
//! payload and refuses anything else. Nothing here is trusted by the helper.

#[cfg(windows)]
mod launch_windows;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::widgets::scope::require_main;

/// Envelope version; must match `consent::request::REQUEST_VERSION`.
pub const REQUEST_VERSION: u16 = 1;

/// Directory for single-use request files, inside this user's own temp
/// directory. Its permissions are not what makes the mechanism sound - see
/// the module docs - only its per-user location keeps the payload away from
/// other unprivileged users.
const REQUEST_DIR_NAME: &str = "arcane-uplink-consent";

/// How long to wait for the elevated helper once it has been launched. The
/// UAC prompt itself sits inside this window, so it is generous; a helper
/// that outlives it is abandoned rather than waited on forever.
///
/// Deliberately **longer** than the helper's 120 s freshness window
/// (`consent::request::MAX_REQUEST_AGE_MS`): the two answer different
/// questions. The freshness window bounds how long an approval stays
/// performable, which is a security property and is not worth widening just
/// to fit a slow human; this timeout only bounds how long the app waits for
/// a child it has already launched. A user who leaves the prompt up past the
/// window is therefore still waited for, and gets
/// [`ElevationOutcome::Expired`] - "try again" - rather than the helper's
/// security-refusal copy. See `ExitCodes::REQUEST_EXPIRED`.
const HELPER_TIMEOUT: Duration = Duration::from_secs(180);

/// The `(pillar, Configure command)` pairs this app will raise a prompt for.
///
/// **Not a security boundary** - see the module docs. It mirrors
/// `consent::request::ALLOWED_COMMANDS` so a command that the elevated helper
/// would refuse never costs the user a UAC prompt first.
///
/// Empty since item 20-13, mirroring the helper: its one row (reachability
/// `UpsertTarget`) no longer needs elevation, so every request is refused
/// here without a prompt. Removing this module is a `BACKLOG.md` item.
pub const HOST_ALLOWED_COMMANDS: &[(&str, &str)] = &[];

/// What the app tells the frontend happened. Every outcome the user can hit
/// is distinct, so the UI never has to guess: a cancelled prompt in
/// particular must leave the form exactly as it was, not look like a failure
/// or a success.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum ElevationOutcome {
    /// The elevated helper ran and the agent accepted the action.
    Completed,
    /// The UAC prompt was dismissed or denied. Nothing ran, nothing changed.
    Cancelled,
    /// This platform has no in-the-moment consent flow (everything but
    /// Windows: Linux already prompts per request through polkit).
    Unsupported { reason: String },
    /// Refused before any prompt, or by the elevated helper itself.
    Refused { reason: String },
    /// The prompt was approved, but too late: the request had already aged
    /// out of the helper's freshness window. Distinct from `Refused` because
    /// nothing is wrong and the honest answer is "try again" - so the UI
    /// keeps offering the affordance, which it does not do for a refusal.
    Expired { reason: String },
    /// The helper ran, but the agent refused the command it was given.
    AgentRejected { reason: String },
    /// The helper could not reach the agent, or failed for another reason.
    Failed { reason: String },
}

/// The payload written to the single-use request file.
///
/// Field names and order mirror `uplink_agent::consent::request::
/// ElevatedRequest`, which deserialises it with `deny_unknown_fields`. The
/// two crates cannot share the type (`uplink-ui` deliberately does not depend
/// on `uplink-agent`), so [`tests::the_request_shape_matches_the_helpers_contract`]
/// here and `the_json_the_app_writes_is_the_contract_the_helper_parses` there
/// pin the same literal from both sides.
#[derive(Debug, Clone, Serialize)]
struct ElevatedRequest {
    version: u16,
    pillar: String,
    command: serde_json::Value,
    issued_at_ms: u64,
}

/// Serialises one request and returns `(bytes, sha256 hex of those bytes)`.
fn build_request(
    pillar: &str,
    command: serde_json::Value,
    now_ms: u64,
) -> Result<(Vec<u8>, String), String> {
    let request = ElevatedRequest {
        version: REQUEST_VERSION,
        pillar: pillar.to_string(),
        command,
        issued_at_ms: now_ms,
    };
    let bytes = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
    let digest = sha256_hex(&bytes);
    Ok((bytes, digest))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// A request file that is removed however this function returns - including
/// on a cancelled prompt, a panic path or an early error - so an approval can
/// never be replayed from something left behind. The elevated helper also
/// deletes it as soon as it has read it; this is the belt to that braces.
struct RequestFile {
    path: PathBuf,
}

impl RequestFile {
    /// Writes `bytes` to a fresh, randomly named file. `create_new` means a
    /// pre-created path is never written through, and the name comes from the
    /// OS CSPRNG so it cannot be predicted in the first place.
    fn create(directory: &Path, bytes: &[u8]) -> Result<Self, String> {
        use std::io::Write as _;
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
        for _ in 0..8 {
            let path = directory.join(format!("{}.json", random_stem()?));
            match std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
            {
                Ok(mut file) => {
                    file.write_all(bytes)
                        .and_then(|()| file.sync_all())
                        .map_err(|error| {
                            let _ = std::fs::remove_file(&path);
                            format!("could not write the request: {error}")
                        })?;
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("could not create the request file: {error}")),
            }
        }
        Err("could not create a request file with an unused name".to_string())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RequestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn random_stem() -> Result<String, String> {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random source: {error}"))?;
    Ok(bytes.iter().fold(String::with_capacity(32), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    }))
}

/// The `Configure` command's variant name, read straight off the JSON. Used
/// only by [`HOST_ALLOWED_COMMANDS`]; the helper re-derives the same name
/// from the *decoded* command and does not trust this.
///
/// Matches only serde's externally tagged shape for a command that carries a
/// body - a single-key object whose value is itself an object, i.e.
/// `{"Configure":{"UpsertTarget":{..}}}`. Every allow-listed command is a
/// newtype or struct variant, so nothing else can be one.
///
/// A bare `{"Configure":"UpsertTarget"}` used to match here. It named an
/// allow-listed command, so it passed this filter and cost the user a UAC
/// prompt - and then the helper's `decode()` refused it as `Malformed`,
/// because a unit-variant encoding can never deserialise into a newtype
/// variant. Failing closed, but spending a prompt on a payload that can only
/// ever be refused is precisely what this pre-filter exists to avoid.
fn configure_command_name(command: &serde_json::Value) -> Option<&str> {
    let fields = command.get("Configure")?.as_object()?;
    if fields.len() != 1 {
        return None;
    }
    let (name, body) = fields.iter().next()?;
    body.is_object().then_some(name.as_str())
}

fn host_allows(pillar: &str, command: &serde_json::Value) -> bool {
    configure_command_name(command).is_some_and(|name| {
        HOST_ALLOWED_COMMANDS
            .iter()
            .any(|(p, c)| *p == pillar && *c == name)
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Performs one `Configure` command with a fresh UAC prompt.
///
/// Main window only, twice over: `capabilities/default.json` grants
/// `allow-elevated-pillar-request` to `main` alone (asserted by
/// `tests/command_acl.rs`), and [`require_main`] refuses a `widget-*` label
/// again here at runtime. A widget window must never be able to raise an
/// elevation prompt.
#[tauri::command]
pub async fn elevated_pillar_request(
    window: tauri::Window,
    pillar: String,
    command: serde_json::Value,
) -> Result<ElevationOutcome, String> {
    require_main(window.label())?;
    if !host_allows(&pillar, &command) {
        // Refused without a prompt: the helper would refuse it anyway, and an
        // unexplained UAC dialog is worse than an immediate no.
        return Ok(ElevationOutcome::Refused {
            reason: format!("'{pillar}' does not support in-app elevation for this action"),
        });
    }
    run_elevated(pillar, command).await
}

#[cfg(not(windows))]
async fn run_elevated(
    _pillar: String,
    _command: serde_json::Value,
) -> Result<ElevationOutcome, String> {
    Ok(ElevationOutcome::Unsupported {
        reason: "in-app elevation is a Windows-only flow; this platform authorises each \
                 privileged request on its own"
            .to_string(),
    })
}

#[cfg(windows)]
async fn run_elevated(
    pillar: String,
    command: serde_json::Value,
) -> Result<ElevationOutcome, String> {
    // `ShellExecuteExW` and the wait on the child both block, so they never
    // run on the webview's thread.
    tauri::async_runtime::spawn_blocking(move || elevate_now(&pillar, command))
        .await
        .map_err(|error| format!("the elevation task failed: {error}"))?
}

#[cfg(windows)]
fn elevate_now(pillar: &str, command: serde_json::Value) -> Result<ElevationOutcome, String> {
    use launch_windows::{ElevatedLaunch, LaunchResult};

    let helper = helper_path()?;
    let (bytes, digest) = build_request(pillar, command, now_ms())?;
    // Dropped - and the file removed - on every path out of this function.
    let file = RequestFile::create(&std::env::temp_dir().join(REQUEST_DIR_NAME), &bytes)?;

    let launch = ElevatedLaunch {
        program: &helper,
        request: file.path(),
        digest: &digest,
        timeout: HELPER_TIMEOUT,
    };
    Ok(match launch.run() {
        LaunchResult::Exited(code) => outcome_for_exit_code(code),
        LaunchResult::Cancelled => ElevationOutcome::Cancelled,
        LaunchResult::TimedOut => ElevationOutcome::Failed {
            reason: "the elevated helper did not finish in time".to_string(),
        },
        LaunchResult::Failed(reason) => ElevationOutcome::Failed { reason },
    })
}

/// `uplink-agent.exe` next to this executable - never a path from the
/// frontend, and never resolved through `PATH`.
#[cfg(windows)]
fn helper_path() -> Result<PathBuf, String> {
    let directory = std::env::current_exe()
        .map_err(|error| format!("could not locate this executable: {error}"))?
        .parent()
        .ok_or_else(|| "this executable has no parent directory".to_string())?
        .to_path_buf();
    let helper = directory.join("uplink-agent.exe");
    if !helper.is_file() {
        return Err(format!(
            "the agent helper was not found at {}",
            helper.display()
        ));
    }
    Ok(helper)
}

/// The helper's exit codes (`uplink_agent::consent::helper::ExitCodes`) are
/// its whole result channel, so each one maps to a distinct, honest outcome.
/// An unrecognised code is a failure, never a success.
fn outcome_for_exit_code(code: u32) -> ElevationOutcome {
    match code {
        0 => ElevationOutcome::Completed,
        10 => ElevationOutcome::Refused {
            reason: "Windows did not actually elevate the helper, so the agent would refuse it \
                     for the same reason as before"
                .to_string(),
        },
        11 => ElevationOutcome::Refused {
            reason: "the elevated helper refused the request. It performs only a fixed set of \
                     actions, and checks that the request still matches the one you approved."
                .to_string(),
        },
        12 => ElevationOutcome::Failed {
            reason: "the elevated helper could not reach the Arcane Uplink agent".to_string(),
        },
        13 => ElevationOutcome::AgentRejected {
            reason: "the agent was reached with your approval but refused the change. The reason \
                     was recorded in the agent's uplink-elevated-consent.log."
                .to_string(),
        },
        16 => ElevationOutcome::Expired {
            reason: "the request expired before it was approved - approvals are only valid for \
                     two minutes. Nothing was changed; try again."
                .to_string(),
        },
        15 => ElevationOutcome::Unsupported {
            reason: "this build of the agent has no in-the-moment consent flow".to_string(),
        },
        other => ElevationOutcome::Failed {
            reason: format!("the elevated helper exited with code {other}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cross-crate contract. `uplink-ui` does not depend on
    /// `uplink-agent`, so this exact literal is also parsed by
    /// `uplink_agent::consent::request::tests::
    /// the_json_the_app_writes_is_the_contract_the_helper_parses`. Change the
    /// shape on either side and one of the two fails.
    const CONTRACT: &str = concat!(
        r#"{"version":1,"pillar":"reachability","command":"#,
        r#"{"Configure":{"RunNow":{"target_id":"t1"}}},"#,
        r#""issued_at_ms":1800000000000}"#
    );

    #[test]
    fn the_request_shape_matches_the_helpers_contract() {
        let (bytes, digest) = build_request(
            "reachability",
            serde_json::json!({ "Configure": { "RunNow": { "target_id": "t1" } } }),
            1_800_000_000_000,
        )
        .expect("builds");
        assert_eq!(String::from_utf8(bytes.clone()).expect("utf-8"), CONTRACT);
        assert_eq!(digest, sha256_hex(CONTRACT.as_bytes()));
        assert_eq!(digest.len(), 64);
    }

    /// The digest is over the *exact* bytes written, so any change to the
    /// payload - however small - produces a different one. This is what the
    /// helper re-computes after the prompt.
    #[test]
    fn the_digest_covers_every_byte_of_the_request() {
        let command = serde_json::json!({ "Configure": { "RunNow": { "target_id": "t1" } } });
        let other = serde_json::json!({ "Configure": { "RunNow": { "target_id": "t2" } } });
        let (_, a) = build_request("reachability", command.clone(), 1).expect("builds");
        let (_, b) = build_request("reachability", other, 1).expect("builds");
        let (_, later) = build_request("reachability", command, 2).expect("builds");
        assert_ne!(a, b, "a different target must change the digest");
        assert_ne!(a, later, "a different timestamp must change the digest");
    }

    /// The prompt is only offered for what the helper would actually accept.
    /// This mirrors, and does not replace, the helper's own allow-list -
    /// which is empty since item 20-13, so nothing reaches a prompt, not even
    /// the `UpsertTarget` that used to.
    #[test]
    fn only_mirrored_allow_list_commands_reach_a_prompt() {
        assert_eq!(HOST_ALLOWED_COMMANDS, &[] as &[(&str, &str)]);
        let upsert = serde_json::json!({ "Configure": { "UpsertTarget": { "id": "t1" } } });
        assert!(!host_allows("reachability", &upsert));
        assert!(!host_allows(
            "reachability",
            &serde_json::json!({ "Configure": { "RunNow": { "target_id": "t1" } } })
        ));
        assert!(!host_allows(
            "reachability",
            &serde_json::json!({ "Read": "Targets" })
        ));
        assert!(!host_allows("alerts", &upsert));
        assert!(!host_allows(
            "reachability",
            &serde_json::json!("UpsertTarget")
        ));
    }

    /// The pre-filter exists to stop a payload the helper is certain to
    /// refuse from costing a UAC prompt first. A payload that merely *names*
    /// an allow-listed command without carrying its body is exactly that
    /// case: `UpsertTarget` is a newtype variant, so the helper's `decode()`
    /// always rejects a bare string as `Malformed`.
    ///
    /// This stays a UX filter: the helper re-derives the command name from
    /// the decoded payload and trusts nothing decided here.
    #[test]
    fn a_payload_the_helper_always_rejects_never_costs_a_prompt() {
        for never in [
            // Unit-variant encoding of a variant that has a body.
            serde_json::json!({ "Configure": "UpsertTarget" }),
            // Ambiguous: serde accepts no externally tagged enum with two
            // tags, so this can only ever fail to decode.
            serde_json::json!({
                "Configure": { "UpsertTarget": { "id": "t1" }, "RunNow": { "target_id": "t1" } }
            }),
            // A named command with a body that is not an object.
            serde_json::json!({ "Configure": { "UpsertTarget": "t1" } }),
            serde_json::json!({ "Configure": { "UpsertTarget": null } }),
            serde_json::json!({ "Configure": [] }),
            serde_json::json!({ "Configure": {} }),
        ] {
            assert!(
                !host_allows("reachability", &never),
                "{never} must not reach a prompt"
            );
        }
    }

    #[test]
    fn a_request_file_is_unpredictable_and_removed_when_dropped() {
        let temp =
            std::env::temp_dir().join(format!("arcane-uplink-consent-test-{}", std::process::id()));
        let first = RequestFile::create(&temp, b"{}").expect("creates");
        let second = RequestFile::create(&temp, b"{}").expect("creates");
        assert_ne!(first.path(), second.path(), "names must not collide");
        let path = first.path().to_path_buf();
        assert!(path.is_file());
        assert_eq!(std::fs::read(&path).expect("read"), b"{}");
        drop(first);
        assert!(!path.exists(), "the single-use file must be removed");
        drop(second);
        let _ = std::fs::remove_dir_all(&temp);
    }

    /// Only exit code 0 means the change happened. Everything else - a
    /// refusal, an unreachable agent, an unknown code - must be reported as
    /// something other than success.
    #[test]
    fn only_a_zero_exit_code_reports_success() {
        assert_eq!(outcome_for_exit_code(0), ElevationOutcome::Completed);
        for code in [1u32, 10, 11, 12, 13, 14, 15, 16, 255, 0xC0000005] {
            assert_ne!(
                outcome_for_exit_code(code),
                ElevationOutcome::Completed,
                "exit code {code} must not read as success"
            );
        }
        assert!(matches!(
            outcome_for_exit_code(13),
            ElevationOutcome::AgentRejected { .. }
        ));
        assert!(matches!(
            outcome_for_exit_code(11),
            ElevationOutcome::Refused { .. }
        ));
    }

    /// A slow human is not a security refusal. `ExitCodes::REQUEST_EXPIRED`
    /// exists so the app can say "try again" instead of quoting the helper's
    /// "it performs only a fixed set of actions" copy at someone who simply
    /// left the UAC dialog up for two minutes.
    #[test]
    fn an_expired_request_is_reported_as_expiry_not_as_a_refusal() {
        let expired = outcome_for_exit_code(16);
        assert!(
            matches!(expired, ElevationOutcome::Expired { .. }),
            "{expired:?}"
        );
        let ElevationOutcome::Expired { reason } = &expired else {
            unreachable!()
        };
        assert!(reason.contains("expired"), "{reason}");
        assert!(reason.contains("try again"), "{reason}");
        assert!(
            !reason.contains("fixed set of actions"),
            "expiry must not borrow the refusal copy: {reason}"
        );
        assert_ne!(expired, outcome_for_exit_code(11));

        // The app waits longer than the helper's freshness window, so this
        // outcome is reachable rather than being pre-empted by a timeout.
        assert!(HELPER_TIMEOUT >= Duration::from_millis(120_000));
    }
}
