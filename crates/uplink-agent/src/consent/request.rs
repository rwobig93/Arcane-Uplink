//! What the elevated helper accepts - its allow-list, its payload contract
//! and the digest that binds a request to the launch the user approved.
//!
//! Every check here runs *inside the elevated process*. The unelevated caller
//! performs the same allow-list check first, but only so a command that could
//! never succeed does not raise a pointless UAC prompt; nothing in this file
//! trusts it.

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uplink_proto::reachability;

use crate::authz::{ConsentClass, ConsentClassified};
use crate::consent::breaks_a_log_line;

/// Envelope version. Bumped only for an incompatible payload change; the
/// helper refuses anything else rather than guessing.
pub const REQUEST_VERSION: u16 = 1;

/// Hard cap on the request file. A reachability target with a full condition
/// list is well under a kilobyte; this only bounds what a hostile file can
/// make the helper read before the digest check rejects it.
pub const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// How long a minted request stays performable. The user is approving a UAC
/// prompt that is already on screen, so this is generous for a human and
/// still short enough that a request file left behind by a crash is inert.
pub const MAX_REQUEST_AGE_MS: u64 = 120_000;

/// Tolerance for a request stamped slightly in the future (clock jitter
/// between minting and the elevated process reading it).
pub const MAX_REQUEST_SKEW_MS: u64 = 5_000;

/// One `(pillar, Configure command)` pair the elevated helper may perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllowedCommand {
    pub pillar: &'static str,
    pub command: &'static str,
}

/// **The entire security surface of the elevated helper.**
///
/// A `(pillar, command)` pair that is not named here is refused, so the
/// helper never becomes a general "run this as administrator" oracle. Adding
/// a row grants an elevated, user-approved execution path to that command, so
/// a row may only be added with an argument for why a single UAC prompt is
/// the right price for it.
///
/// Today: reachability target creation only - the case the user asked for
/// (item 19-8). The mechanism is generic over the `Egress`-classified set
/// (`ConsentPolicy::TABLE` in `authz.rs`), so alert channels can adopt it by
/// adding a row plus an [`ApprovedAction`] variant; nothing else is wired.
pub const ALLOWED_COMMANDS: &[AllowedCommand] = &[AllowedCommand {
    pillar: reachability::PILLAR,
    command: "UpsertTarget",
}];

/// The request the app writes for one approved action.
///
/// `deny_unknown_fields`: a payload carrying anything this build does not
/// understand is refused rather than partially honoured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElevatedRequest {
    /// Must equal [`REQUEST_VERSION`].
    pub version: u16,
    /// Pillar name, e.g. `"reachability"`.
    pub pillar: String,
    /// The pillar's own `Command` JSON - the identical value the unelevated
    /// path would have sent through `pillar_request`.
    pub command: serde_json::Value,
    /// Unix milliseconds when the app minted this request.
    pub issued_at_ms: u64,
}

/// A request that passed every check: a typed command the helper may send.
///
/// One variant per allow-listed pillar. Keeping this an enum rather than a
/// raw `serde_json::Value` means the helper can only ever transmit a value it
/// fully decoded: any field the payload carried that this build does not know
/// is dropped at decode and never reaches the agent.
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovedAction {
    Reachability(reachability::ConfigureCommand),
}

impl ApprovedAction {
    pub fn pillar(&self) -> &'static str {
        match self {
            Self::Reachability(_) => reachability::ConfigureCommand::PILLAR,
        }
    }

    /// The command's stable name, taken from the same
    /// [`ConsentClassified::command_name`] the consent gate itself uses, so
    /// the allow-list and the gate cannot name a command differently.
    pub fn command_name(&self) -> &'static str {
        match self {
            Self::Reachability(command) => command.command_name(),
        }
    }

    /// The consent class the agent would apply to this command.
    pub fn consent_class(&self) -> ConsentClass {
        match self {
            Self::Reachability(command) => command.consent_class(),
        }
    }

    /// A short, non-secret description for the audit log. Deliberately omits
    /// a service check URL, which review finding F5 treats as a secret; the
    /// target id and host are `Read`-tier values already.
    pub fn audit_detail(&self) -> String {
        match self {
            Self::Reachability(reachability::ConfigureCommand::UpsertTarget(target)) => format!(
                "target={} host={}",
                sanitise(&target.id),
                sanitise(&target.host)
            ),
            Self::Reachability(reachability::ConfigureCommand::RemoveTarget { target_id })
            | Self::Reachability(reachability::ConfigureCommand::RunNow { target_id }) => {
                format!("target={}", sanitise(target_id))
            }
        }
    }
}

/// Why a request was refused. Every variant is a refusal to act: there is no
/// "warn and continue" path.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RequestError {
    #[error("the request path is not a single-use consent request file: {0}")]
    BadRequestPath(String),
    #[error("the launch digest is not 64 hexadecimal characters")]
    BadDigest,
    #[error("the request file could not be read: {0}")]
    Unreadable(String),
    #[error("the request file is not a regular file")]
    NotAFile,
    #[error("the request file is larger than the 64 KiB limit")]
    TooLarge,
    #[error(
        "the request file does not match the digest fixed when the user approved this launch - \
         it was replaced, truncated or corrupted after approval"
    )]
    DigestMismatch,
    #[error("the request payload is malformed: {0}")]
    Malformed(String),
    #[error("request envelope version {0} is not supported")]
    UnsupportedVersion(u16),
    #[error("'{pillar}/{command}' is not on the elevated helper's allow-list")]
    NotAllowed { pillar: String, command: String },
    #[error("'{pillar}/{command}' does not require elevation, so it is never performed this way")]
    NotEgress { pillar: String, command: String },
    #[error("the request expired before it was performed")]
    Expired,
}

impl ElevatedRequest {
    /// Mints a request for `command` in `pillar`, stamped `now_ms`.
    pub fn new(pillar: impl Into<String>, command: serde_json::Value, now_ms: u64) -> Self {
        Self {
            version: REQUEST_VERSION,
            pillar: pillar.into(),
            command,
            issued_at_ms: now_ms,
        }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, RequestError> {
        serde_json::from_slice(bytes).map_err(|error| RequestError::Malformed(error.to_string()))
    }

    /// Full validation against the shipped [`ALLOWED_COMMANDS`].
    pub fn approve(&self, now_ms: u64) -> Result<ApprovedAction, RequestError> {
        self.approve_with(ALLOWED_COMMANDS, now_ms)
    }

    /// [`Self::approve`] against an injected allow-list, so tests can prove
    /// the checks *around* the list independently of the list's contents.
    /// Production callers use [`Self::approve`].
    pub fn approve_with(
        &self,
        allowed: &[AllowedCommand],
        now_ms: u64,
    ) -> Result<ApprovedAction, RequestError> {
        if self.version != REQUEST_VERSION {
            return Err(RequestError::UnsupportedVersion(self.version));
        }
        if now_ms.saturating_sub(self.issued_at_ms) > MAX_REQUEST_AGE_MS
            || self.issued_at_ms.saturating_sub(now_ms) > MAX_REQUEST_SKEW_MS
        {
            return Err(RequestError::Expired);
        }

        let action = self.decode()?;
        let (pillar, command) = (action.pillar(), action.command_name());

        // The allow-list check. This is the line that keeps the helper from
        // being a general run-as-admin oracle; delete it and
        // `an_allow_listed_command_is_the_only_thing_the_helper_will_perform`
        // fails.
        if !allowed
            .iter()
            .any(|entry| entry.pillar == pillar && entry.command == command)
        {
            return Err(RequestError::NotAllowed {
                pillar: pillar.to_string(),
                command: command.to_string(),
            });
        }

        // Defence in depth: this path exists only to satisfy the elevation
        // gate, so a command the gate would have allowed unelevated must not
        // travel it. Nothing that needs no prompt is worth one.
        if action.consent_class() != ConsentClass::Egress {
            return Err(RequestError::NotEgress {
                pillar: pillar.to_string(),
                command: command.to_string(),
            });
        }

        Ok(action)
    }

    /// Decodes [`Self::command`] into the named pillar's typed `Configure`
    /// command. An unknown pillar, a `Read` command or an undecodable body
    /// all fail closed.
    fn decode(&self) -> Result<ApprovedAction, RequestError> {
        match self.pillar.as_str() {
            reachability::PILLAR => {
                let command: reachability::Command = serde_json::from_value(self.command.clone())
                    .map_err(|error| {
                    RequestError::Malformed(format!("reachability command: {error}"))
                })?;
                match command {
                    reachability::Command::Configure(command) => {
                        Ok(ApprovedAction::Reachability(command))
                    }
                    reachability::Command::Read(_) => Err(RequestError::NotAllowed {
                        pillar: reachability::PILLAR.to_string(),
                        command: "Read".to_string(),
                    }),
                }
            }
            other => Err(RequestError::NotAllowed {
                pillar: sanitise(other),
                command: "<unknown pillar>".to_string(),
            }),
        }
    }
}

/// Reads `path` and returns its request **only if** the bytes hash to
/// `expected_digest` - the sha256 fixed on the elevated child's command line
/// when the user approved the launch.
///
/// This is the anti-substitution check. The file lives in the invoking user's
/// own temp directory and is deleted straight after it is read, but neither
/// of those is what makes the mechanism sound: a local process may overwrite
/// the file at any moment, including between the UAC approval and this read,
/// and the digest is what makes doing so useless.
pub fn load_request(path: &Path, expected_digest: &str) -> Result<ElevatedRequest, RequestError> {
    // Re-checked here as well as by the helper, so no caller of this function
    // can reach the filesystem with an unvetted path.
    validate_request_path(path)?;
    if expected_digest.len() != 64 || !expected_digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RequestError::BadDigest);
    }
    let metadata =
        std::fs::metadata(path).map_err(|error| RequestError::Unreadable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(RequestError::NotAFile);
    }
    if metadata.len() > MAX_REQUEST_BYTES {
        return Err(RequestError::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(|error| RequestError::Unreadable(error.to_string()))?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return Err(RequestError::TooLarge);
    }
    if !digest_of(&bytes).eq_ignore_ascii_case(expected_digest) {
        return Err(RequestError::DigestMismatch);
    }
    ElevatedRequest::parse(&bytes)
}

/// Length of the stem [`REQUEST_FILE_EXTENSION`] follows: 16 CSPRNG bytes in
/// lowercase hex, exactly what `RequestFile::create` mints in
/// `ui/src-tauri/src/elevation/mod.rs`.
pub const REQUEST_STEM_LEN: usize = 32;

/// Extension of a single-use request file.
pub const REQUEST_FILE_EXTENSION: &str = "json";

/// Refuses any path that is not shaped like one of the app's own single-use
/// request files: a `<32 hex>.json` leaf.
///
/// **The helper's arguments are an input surface of their own**, separate
/// from its payload. `--request` arrives on the command line of a process the
/// user has just elevated, and any process in the user's session can ask
/// Windows to elevate `uplink-agent.exe` with arguments of its choosing. Every
/// filesystem operation the helper performs on that path - the stat, the read
/// and above all the single-use *delete* - therefore happens with the
/// administrator token, so the path must be vetted before any of them.
///
/// The name shape is the load-bearing check, and it is deliberately the only
/// one. Comparing the parent against `std::env::temp_dir()` is **not** used:
/// the elevated child need not share the app's `%TEMP%` (over-the-shoulder
/// elevation runs it as a different account entirely, and `AppInfo` does not
/// promise to reproduce the caller's environment), so that comparison would
/// refuse legitimate requests on real machines while adding nothing an
/// attacker in the user's own session could not satisfy anyway - the app's
/// own request directory is writable by that very session.
///
/// What bounds the residual instead is *when* the delete happens: the helper
/// removes the file only once [`load_request`] has returned `Ok`, so a file
/// must both carry this name shape and hash to the digest fixed at approval
/// before it is touched. Aiming the helper at a victim file therefore
/// requires already controlling that file's exact bytes.
pub fn validate_request_path(path: &Path) -> Result<(), RequestError> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(RequestError::BadRequestPath(
            "it has no readable file name".to_string(),
        ));
    };
    let extension_matches = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(REQUEST_FILE_EXTENSION));
    let stem_matches = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| {
            stem.len() == REQUEST_STEM_LEN && stem.bytes().all(|b| b.is_ascii_hexdigit())
        });
    if extension_matches && stem_matches {
        return Ok(());
    }
    // Sanitised and bounded: this text reaches an audit line, and the value
    // it describes is attacker-supplied.
    Err(RequestError::BadRequestPath(format!(
        "'{}' is not {REQUEST_STEM_LEN} hexadecimal characters followed by '.{REQUEST_FILE_EXTENSION}'",
        sanitise(name)
    )))
}

/// Lowercase hex sha256 of `bytes` - the value the app puts on the elevated
/// child's command line and [`load_request`] re-computes.
pub fn digest_of(bytes: &[u8]) -> String {
    crate::updates::verify::sha256_hex(bytes)
}

/// Caps and strips caller-supplied text before it reaches a log line or an
/// error message. Line-breaking characters (newlines and the two Unicode
/// line separators - see [`breaks_a_log_line`]) would otherwise let a
/// crafted target id forge extra audit rows.
pub(crate) fn sanitise(value: &str) -> String {
    value
        .chars()
        .filter(|c| !breaks_a_log_line(*c))
        .take(96)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::reachability::{
        CheckKind, ConfigureCommand, HttpMethod, ServiceCheck, Target,
    };

    const NOW: u64 = 1_800_000_000_000;

    fn request(pillar: &str, command: serde_json::Value) -> ElevatedRequest {
        ElevatedRequest::new(pillar, command, NOW)
    }

    fn configure(command: ConfigureCommand) -> serde_json::Value {
        serde_json::to_value(reachability::Command::Configure(command))
            .expect("a configure command serialises")
    }

    fn upsert_target() -> serde_json::Value {
        configure(ConfigureCommand::UpsertTarget(Target::new(
            "t1",
            "example.internal",
        )))
    }

    fn run_now() -> serde_json::Value {
        configure(ConfigureCommand::RunNow {
            target_id: "t1".into(),
        })
    }

    fn remove_target() -> serde_json::Value {
        configure(ConfigureCommand::RemoveTarget {
            target_id: "t1".into(),
        })
    }

    /// **The most important test in item 19-8.** The elevated helper must
    /// perform only what [`ALLOWED_COMMANDS`] names. Delete or widen that
    /// check in [`ElevatedRequest::approve_with`] and the refusals below turn
    /// into successes - which is precisely the "general run-as-admin oracle"
    /// this item must never ship.
    ///
    /// `RunNow` is the sharpest case: it is a real, `Egress`-classified,
    /// consent-gated reachability command that the *same* helper code path
    /// could otherwise perform, so it is refused by the allow-list alone -
    /// not by a decode failure, an unknown pillar or the class check.
    #[test]
    fn an_allow_listed_command_is_the_only_thing_the_helper_will_perform() {
        let approved = request(reachability::PILLAR, upsert_target())
            .approve(NOW)
            .expect("the one allow-listed command must be performable");
        assert_eq!(approved.pillar(), "reachability");
        assert_eq!(approved.command_name(), "UpsertTarget");

        for (case, payload) in [("RunNow", run_now()), ("RemoveTarget", remove_target())] {
            let error = request(reachability::PILLAR, payload)
                .approve(NOW)
                .expect_err("only UpsertTarget is allow-listed today");
            assert!(
                matches!(error, RequestError::NotAllowed { ref command, .. } if command == case),
                "{case} must be refused by the allow-list itself, got {error:?}"
            );
        }

        // A pillar the helper has no decoder for at all.
        let error = request(
            "alerts",
            serde_json::json!({ "Configure": { "TestChannel": { "channel_id": "c1" } } }),
        )
        .approve(NOW)
        .expect_err("no other pillar is wired");
        assert!(
            matches!(error, RequestError::NotAllowed { .. }),
            "{error:?}"
        );

        // And a Read command, which must never travel an elevated path.
        let read = serde_json::to_value(reachability::Command::Read(
            reachability::ReadCommand::Targets,
        ))
        .expect("a read command serialises");
        let error = request(reachability::PILLAR, read)
            .approve(NOW)
            .expect_err("reads are never elevated");
        assert!(
            matches!(error, RequestError::NotAllowed { .. }),
            "{error:?}"
        );
    }

    /// The allow-list is the *only* thing standing between `RunNow` and an
    /// elevated execution: widen it and the same request goes through. This
    /// is what makes the refusals above meaningful rather than an accident of
    /// some other check.
    #[test]
    fn widening_the_allow_list_is_what_changes_the_answer() {
        const WIDENED: &[AllowedCommand] = &[
            AllowedCommand {
                pillar: "reachability",
                command: "UpsertTarget",
            },
            AllowedCommand {
                pillar: "reachability",
                command: "RunNow",
            },
        ];
        assert!(request(reachability::PILLAR, run_now())
            .approve(NOW)
            .is_err());
        assert!(request(reachability::PILLAR, run_now())
            .approve_with(WIDENED, NOW)
            .is_ok());
    }

    /// A command the consent gate would allow unelevated must not be
    /// performed through an elevated helper even if someone allow-lists it:
    /// a UAC prompt is only ever the price of an `Egress` action.
    #[test]
    fn a_local_setting_command_is_refused_even_when_allow_listed() {
        const WIDENED: &[AllowedCommand] = &[AllowedCommand {
            pillar: "reachability",
            command: "RemoveTarget",
        }];
        let error = request(reachability::PILLAR, remove_target())
            .approve_with(WIDENED, NOW)
            .expect_err("RemoveTarget is a LocalSetting");
        assert!(matches!(error, RequestError::NotEgress { .. }), "{error:?}");
    }

    #[test]
    fn malformed_and_unknown_field_payloads_are_refused() {
        // Unknown envelope field.
        let mut value = serde_json::to_value(request(reachability::PILLAR, upsert_target()))
            .expect("the envelope serialises");
        value
            .as_object_mut()
            .expect("the envelope is an object")
            .insert("run_as".into(), serde_json::json!("SYSTEM"));
        let bytes = serde_json::to_vec(&value).expect("re-serialises");
        assert!(
            matches!(
                ElevatedRequest::parse(&bytes),
                Err(RequestError::Malformed(_))
            ),
            "an unknown envelope field must fail closed"
        );

        // Not JSON at all, and JSON of the wrong shape.
        assert!(matches!(
            ElevatedRequest::parse(b"not json"),
            Err(RequestError::Malformed(_))
        ));
        assert!(matches!(
            ElevatedRequest::parse(br#"{"version":1,"pillar":"reachability"}"#),
            Err(RequestError::Malformed(_))
        ));

        // Right envelope, undecodable command body.
        let error = request(reachability::PILLAR, serde_json::json!({ "Configure": 7 }))
            .approve(NOW)
            .expect_err("a body that is not a Configure command must be refused");
        assert!(matches!(error, RequestError::Malformed(_)), "{error:?}");

        // Wrong envelope version.
        let mut stale = request(reachability::PILLAR, upsert_target());
        stale.version = REQUEST_VERSION + 1;
        assert!(matches!(
            stale.approve(NOW),
            Err(RequestError::UnsupportedVersion(_))
        ));
    }

    /// A field this build does not know is dropped at decode and never
    /// reaches the agent, so the helper can only ever send a value it fully
    /// understands.
    #[test]
    fn unknown_command_fields_never_reach_the_agent() {
        let mut command = upsert_target();
        command["Configure"]["UpsertTarget"]
            .as_object_mut()
            .expect("the target is an object")
            .insert("raw_socket".into(), serde_json::json!(true));
        let approved = request(reachability::PILLAR, command)
            .approve(NOW)
            .expect("the known fields still decode");
        let ApprovedAction::Reachability(ConfigureCommand::UpsertTarget(target)) = approved else {
            panic!("expected an upsert");
        };
        let round_tripped = serde_json::to_value(&target).expect("the target serialises");
        assert!(round_tripped.get("raw_socket").is_none());
    }

    #[test]
    fn a_stale_or_future_request_is_refused() {
        let minted = request(reachability::PILLAR, upsert_target());
        assert!(matches!(
            minted.approve(NOW + MAX_REQUEST_AGE_MS + 1),
            Err(RequestError::Expired)
        ));
        assert!(minted.approve(NOW + MAX_REQUEST_AGE_MS).is_ok());
        assert!(matches!(
            minted.approve(NOW - MAX_REQUEST_SKEW_MS - 1),
            Err(RequestError::Expired)
        ));
    }

    /// The cross-crate contract. `uplink-ui` deliberately does not depend on
    /// `uplink-agent`, so this literal is the shared artefact: it is the
    /// exact output of `ui/src-tauri/src/elevation/mod.rs::build_request`,
    /// pinned there by `the_request_shape_matches_the_helpers_contract`.
    /// Change the envelope on either side without the other and one of the
    /// two tests fails - which is the only automated protection against a
    /// drift that would otherwise show up as the feature silently failing
    /// closed on a real elevated run.
    #[test]
    fn the_json_the_app_writes_is_the_contract_the_helper_parses() {
        const FROM_THE_APP: &str = concat!(
            r#"{"version":1,"pillar":"reachability","command":"#,
            r#"{"Configure":{"RunNow":{"target_id":"t1"}}},"#,
            r#""issued_at_ms":1800000000000}"#
        );
        let request = ElevatedRequest::parse(FROM_THE_APP.as_bytes())
            .expect("the app's own envelope must parse here");
        assert_eq!(request.version, REQUEST_VERSION);
        assert_eq!(request.pillar, "reachability");
        assert_eq!(request.issued_at_ms, 1_800_000_000_000);
        // It decodes to a real reachability command (refused by the
        // allow-list, which is a separate concern from the envelope).
        assert!(matches!(
            request.approve(1_800_000_000_000),
            Err(RequestError::NotAllowed { .. })
        ));
    }

    /// The `--request` argument is an input surface in its own right: it
    /// arrives on the command line of a process the user has just elevated.
    /// Only the `<32 hex>.json` leaf the app itself mints is accepted, and
    /// the check must happen before the path reaches the filesystem at all -
    /// `load_request` runs it first for exactly that reason.
    #[test]
    fn only_the_apps_own_request_file_name_shape_is_accepted() {
        let stem = "0123456789abcdef0123456789ABCDEF";
        assert_eq!(stem.len(), REQUEST_STEM_LEN);
        for accepted in [
            format!(r"C:\Users\u\AppData\Local\Temp\arcane-uplink-consent\{stem}.json"),
            format!("{stem}.JSON"),
            format!("/tmp/arcane-uplink-consent/{stem}.json"),
        ] {
            validate_request_path(Path::new(&accepted))
                .unwrap_or_else(|error| panic!("{accepted} must be accepted: {error}"));
        }

        for refused in [
            // The reported attack: an arbitrary file, deleted as admin.
            r"C:\Users\u\Documents\payroll.xlsx".to_string(),
            r"C:\Windows\System32\drivers\etc\hosts".to_string(),
            // Right extension, wrong stem.
            r"C:\Windows\win.json".to_string(),
            format!("{}.json", &stem[..31]),
            format!("{stem}0.json"),
            format!("{}.json", "z".repeat(REQUEST_STEM_LEN)),
            // Right stem, wrong extension - including a stream suffix.
            format!("{stem}.txt"),
            format!("{stem}.json.exe"),
            format!("{stem}.json:zone"),
            stem.to_string(),
            String::new(),
        ] {
            assert!(
                matches!(
                    validate_request_path(Path::new(&refused)),
                    Err(RequestError::BadRequestPath(_))
                ),
                "{refused:?} must be refused"
            );
        }
    }

    /// The refusal names what was supplied so an operator can see a bad path
    /// was used, but that name is attacker-controlled, so it is bounded and
    /// stripped of anything that could forge an audit row.
    #[test]
    fn a_refused_path_is_reported_without_letting_it_forge_a_log_row() {
        let hostile = format!("{}\u{2028}[forged] pid=1.json", "x".repeat(200));
        let Err(error) = validate_request_path(Path::new(&hostile)) else {
            panic!("a hostile name must be refused");
        };
        let text = error.to_string();
        assert!(!text.contains('\u{2028}'), "{text}");
        assert!(!text.contains('\n'), "{text}");
        assert!(
            text.contains("xxx"),
            "it still says what was supplied: {text}"
        );
        // Bounded: `sanitise` caps the caller's text at 96 characters, so a
        // 200-character name cannot flood the row it is recorded in.
        assert!(!text.contains(&"x".repeat(97)), "{text}");
        assert!(text.len() < 256, "{} characters: {text}", text.len());
    }

    /// U+2028/U+2029 are category `Zl`/`Zp`, not `Cc`, so `is_control` lets
    /// them through - and several log viewers treat them as line breaks.
    #[test]
    fn sanitise_strips_unicode_line_separators() {
        assert_eq!(sanitise("a\u{2028}b\u{2029}c\nd"), "abcd");
    }

    #[test]
    fn audit_detail_never_carries_a_service_check_url_or_a_newline() {
        let mut target = Target::new("t\n1", "host\u{2028}\r.internal");
        target.check = Some(ServiceCheck::new(
            CheckKind::Http {
                url: "https://example.test/hooks/SUPERSECRET".into(),
                method: HttpMethod::Get,
            },
            ["[STATUS] == 200"],
        ));
        let detail =
            ApprovedAction::Reachability(ConfigureCommand::UpsertTarget(target)).audit_detail();
        assert!(!detail.contains("SUPERSECRET"), "{detail}");
        assert!(!detail.contains('\n') && !detail.contains('\r'), "{detail}");
        assert!(!detail.contains('\u{2028}'), "{detail}");
    }
}
