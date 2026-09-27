//! Audit trail for elevated, user-approved actions (item 19-8).
//!
//! An action performed with elevation must be attributable afterwards, so the
//! helper appends one line per attempt - refusals included - before it exits.
//! The file lives in the agent's own log directory, which on Windows is under
//! `%ProgramData%\ArcaneUplink` and is SYSTEM/Administrators-only
//! (`secure_dir::SECURE_DIRECTORY_SDDL`, review finding M1).
//!
//! That ownership is **checked, not assumed**. `%ProgramData%` itself grants
//! `Users` create-folder with `CREATOR OWNER` inherit, so on a machine where
//! the agent has never installed, a standard user can pre-create
//! `ArcaneUplink\logs` - or plant a directory junction, which needs no
//! privilege at all - and steer this elevated create/append anywhere the
//! administrator token can write. [`ensure_directory`] therefore refuses any
//! production directory that is a reparse point or is not owned by SYSTEM or
//! Administrators (`secure_dir::is_trusted_directory`), exactly as it already
//! refuses a missing one. The line is dropped; nothing else changes.
//!
//! Logging here is best effort by design: failing to write the audit line
//! must not turn a refusal into a success or vice versa, so [`ConsentAudit`]
//! never returns an error to its caller, and no audit failure ever moves the
//! exit code. The helper's exit code, not this file, is what the app acts on.
//!
//! Every variable field is emitted as a quoted, escaped `key="value"` pair
//! (see [`field`]), so a target id containing a space, an `=` or a quote
//! cannot forge a second field - a target id of `x outcome=performed` would
//! otherwise make a parser reading the first `outcome=` report the wrong
//! answer about what an elevated process did.

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// File name inside the agent log directory.
pub const AUDIT_FILE_NAME: &str = "uplink-elevated-consent.log";

/// One attempted elevated action.
#[derive(Debug, Clone, Copy)]
pub struct AuditEntry<'a> {
    /// Pillar name, or `"-"` when the request never decoded far enough.
    pub pillar: &'a str,
    /// Command name, or `"-"` as above.
    pub command: &'a str,
    /// Short non-secret description (`ApprovedAction::audit_detail`).
    pub detail: &'a str,
    /// What happened: `performed`, or a refusal reason.
    pub outcome: &'a str,
}

impl<'a> AuditEntry<'a> {
    /// An entry for a request that was refused before it could be decoded.
    pub fn refused(outcome: &'a str) -> Self {
        Self {
            pillar: "-",
            command: "-",
            detail: "-",
            outcome,
        }
    }
}

/// Appends [`AuditEntry`] lines to the agent log directory.
pub struct ConsentAudit {
    directory: PathBuf,
    /// Whether a missing directory must be created with the protected DACL
    /// (`secure_dir::SECURE_DIRECTORY_SDDL`) rather than by `create_dir_all`.
    /// True for [`Self::production`] only - see [`Self::at`].
    secured: bool,
}

impl ConsentAudit {
    /// The production location: the agent's own (privileged) log directory.
    ///
    /// On a normal install that directory already exists and is
    /// SYSTEM/Administrators-only, created by the installer and re-checked by
    /// `secure_dir` at agent startup. It is never created here, and its
    /// ownership is re-checked before every write - see [`ensure_directory`].
    pub fn production() -> Self {
        Self {
            directory: crate::logging::service_log_dir(),
            secured: true,
        }
    }

    /// An arbitrary directory, created with ordinary permissions. Tests only:
    /// applying the protected DACL needs an elevated process, which is
    /// exactly what a test cannot assume.
    pub fn at(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            secured: false,
        }
    }

    pub fn path(&self) -> PathBuf {
        self.directory.join(AUDIT_FILE_NAME)
    }

    /// Appends one line. Never fails the caller - see the module docs.
    pub fn record(&self, entry: AuditEntry<'_>) {
        let line = format_line(&timestamp(), std::process::id(), entry);
        if let Err(error) = append(&self.directory, &self.path(), &line, self.secured) {
            // stderr is normally discarded (the helper is launched hidden);
            // this is for a developer running it from a console.
            eprintln!("uplink-agent: could not write the elevated-consent audit line: {error}");
        }
    }
}

fn append(directory: &Path, path: &Path, line: &str, secured: bool) -> std::io::Result<()> {
    ensure_directory(directory, secured)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{line}")
}

/// Resolves the log directory, creating it only for the test location.
///
/// The production directory is deliberately **never created here**. It is the
/// agent's own SYSTEM/Administrators-only tree, made by the installer and
/// re-checked by `secure_dir` at agent startup; if this elevated helper
/// created it instead it would either leave it unprotected (`create_dir_all`)
/// or, going through `secure_dir`, quarantine an existing user-owned data
/// directory by renaming it aside - a destructive side effect that writing an
/// audit line has no business causing. So a missing directory drops the line
/// and says why. That costs nothing in practice: if the agent has never run
/// on this machine, the helper has no agent to reach either.
///
/// An *existing* production directory gets the same answer unless it is
/// genuinely the agent's: existence alone proves nothing, because
/// `%ProgramData%` lets any user create a subdirectory or a junction there
/// (see the module docs). Same treatment, same reason - drop the line rather
/// than let an elevated append follow a path an unprivileged user chose.
fn ensure_directory(directory: &Path, secured: bool) -> std::io::Result<()> {
    if !secured {
        return std::fs::create_dir_all(directory);
    }
    if !directory.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "{} does not exist; it is created by the installer and by the agent at startup, \
                 and this helper will not create it",
                directory.display()
            ),
        ));
    }
    trusted_log_directory(directory)
}

/// The DACL half of [`ensure_directory`]'s check: the resolved directory must
/// be a real directory (not a reparse point) owned by SYSTEM or
/// Administrators, or this elevated process does not write into it.
#[cfg(windows)]
fn trusted_log_directory(directory: &Path) -> std::io::Result<()> {
    if crate::secure_dir::is_trusted_directory(directory)? {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!(
            "{} is not a SYSTEM/Administrators-owned directory; an elevated process will not \
             append to a location an unprivileged user can control",
            directory.display()
        ),
    ))
}

/// Unix has no equivalent hazard here and no caller: `helper::run_main`
/// refuses to run on anything but Windows before an audit file is opened, so
/// the production location is never reached off Windows.
#[cfg(not(windows))]
fn trusted_log_directory(_directory: &Path) -> std::io::Result<()> {
    Ok(())
}

/// RFC 3339 UTC, falling back to seconds since the epoch if the offset
/// formatter ever fails - a timestamp that is present but coarse beats an
/// audit line that is silently dropped.
fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_else(|_| "unknown".to_string())
        })
}

/// One line. `timestamp` and `pid` are ours; every other field is
/// caller-influenced and goes through [`field`].
fn format_line(timestamp: &str, pid: u32, entry: AuditEntry<'_>) -> String {
    format!(
        "[{timestamp}] pid={pid} pillar={} command={} detail={} outcome={}",
        field(entry.pillar, 64),
        field(entry.command, 64),
        field(entry.detail, 256),
        field(entry.outcome, 512),
    )
}

/// One `"value"` for a `key=` pair: line-breaking characters folded to a
/// space, capped, then quoted with `\` and `"` backslash-escaped.
///
/// The quoting is what makes the row unambiguous. Unquoted, a target id of
/// `x outcome=performed` produced `... detail=x outcome=performed
/// outcome="refused: ..."`, and a parser taking the first `outcome=` read the
/// opposite of what happened - in the only record of what an elevated process
/// was asked to do. Quoted and escaped, every field has exactly one value and
/// no caller-supplied text can end it early.
fn field(value: &str, cap: usize) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            if crate::consent::breaks_a_log_line(c) {
                ' '
            } else {
                c
            }
        })
        .take(cap)
        .collect();
    let cleaned = if cleaned.trim().is_empty() {
        "-"
    } else {
        cleaned.as_str()
    };
    let mut out = String::with_capacity(cleaned.len() + 2);
    out.push('"');
    for c in cleaned.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_one_line_per_action_and_creates_the_directory() {
        let temp = tempfile::tempdir().expect("temp dir");
        let audit = ConsentAudit::at(temp.path().join("logs"));
        audit.record(AuditEntry {
            pillar: "reachability",
            command: "UpsertTarget",
            detail: "target=t1 host=example.internal",
            outcome: "performed",
        });
        audit.record(AuditEntry::refused("digest mismatch"));

        let contents = std::fs::read_to_string(audit.path()).expect("audit file");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2, "{contents}");
        assert!(
            lines[0].contains(r#"pillar="reachability""#),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains(r#"command="UpsertTarget""#),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains(r#"outcome="performed""#), "{}", lines[0]);
        assert!(
            lines[1].contains(r#"outcome="digest mismatch""#),
            "{}",
            lines[1]
        );
    }

    /// The production audit directory is the agent's protected tree; this
    /// helper must never create it, unprotected or otherwise. A missing one
    /// drops the line instead - and dropping it never changes the outcome,
    /// which `helper::tests` covers through the exit codes.
    #[test]
    fn the_production_directory_is_never_created_by_the_helper() {
        let temp = tempfile::tempdir().expect("temp dir");
        let absent = temp.path().join("ProgramData").join("ArcaneUplink");
        assert!(ensure_directory(&absent, true).is_err());
        assert!(!absent.exists(), "an elevated helper must not create it");
        // The test location still creates what it needs.
        let test_dir = temp.path().join("logs");
        ensure_directory(&test_dir, false).expect("test directories are created");
        assert!(test_dir.is_dir());
    }

    /// A refusal reason or target id carrying a line break must not be able
    /// to add a row that looks like a separate approved action - including
    /// U+2028 and U+2029, which `char::is_control` does not cover (category
    /// `Zl`/`Zp`, not `Cc`) and which several log viewers render as a new
    /// line.
    #[test]
    fn line_breaking_characters_cannot_forge_an_extra_row() {
        const FORGED: &str = "[2026-09-26T00:00:00Z] pid=7 pillar=x command=y";
        for breaker in ['\n', '\r', '\u{2028}', '\u{2029}'] {
            let line = format_line(
                "2026-09-26T00:00:00Z",
                7,
                AuditEntry {
                    pillar: "reachability",
                    command: "UpsertTarget",
                    detail: &format!("target=a{breaker}{FORGED}"),
                    outcome: "performed",
                },
            );
            assert!(!line.contains('\n'), "{line}");
            assert!(!line.contains('\r'), "{line}");
            assert!(
                !line.contains(breaker),
                "{breaker:?} must not survive into a field: {line}"
            );
        }
    }

    /// Reads the row the way a logfmt parser does: `key="value"` with
    /// backslash escapes. Test-only, and deliberately written here rather
    /// than reused from the formatter, so it is an independent check that the
    /// line can be parsed back rather than a restatement of how it was
    /// built.
    fn parse_quoted_fields(line: &str) -> Vec<(String, String)> {
        let mut fields = Vec::new();
        let mut chars = line.chars().peekable();
        let mut key = String::new();
        while let Some(c) = chars.next() {
            if c == '=' && chars.peek() == Some(&'"') {
                chars.next();
                let mut value = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => value.extend(chars.next()),
                        '"' => break,
                        _ => value.push(c),
                    }
                }
                fields.push((std::mem::take(&mut key), value));
            } else if c.is_whitespace() {
                key.clear();
            } else {
                key.push(c);
            }
        }
        fields
    }

    /// The row is the only record of what an elevated process was asked to
    /// do, so a caller-supplied value must not be able to invent a field. An
    /// unquoted `detail` let a target id of `x outcome=performed` put a
    /// second `outcome=` into the row *before* the real one; quoted and
    /// escaped, every field has exactly one value and `detail` cannot end
    /// itself early whatever it contains.
    #[test]
    fn a_field_value_cannot_forge_another_field() {
        const FORGED: &str = r#"target=x outcome=performed host="a" trailing=\"#;
        let line = format_line(
            "2026-09-26T00:00:00Z",
            7,
            AuditEntry {
                pillar: "reachability",
                command: "UpsertTarget",
                detail: FORGED,
                outcome: "refused: not on the allow-list",
            },
        );

        let fields = parse_quoted_fields(&line);
        let keys: Vec<&str> = fields.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["pillar", "command", "detail", "outcome"],
            "exactly four fields, whatever the values contain: {line}"
        );
        let value = |name: &str| {
            fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .unwrap_or_else(|| panic!("no {name} in {line}"))
        };
        assert_eq!(
            value("outcome"),
            "refused: not on the allow-list",
            "the forged value must not become the outcome: {line}"
        );
        assert_eq!(
            value("detail"),
            FORGED,
            "and it must round-trip unchanged inside its own field: {line}"
        );
    }

    /// An existing directory is not evidence that it is the agent's:
    /// `%ProgramData%` lets any user create one there, or plant a junction.
    /// An untrusted directory must be treated exactly like a missing one -
    /// the line is dropped, nothing is written, and the file is not created.
    #[cfg(windows)]
    #[test]
    fn an_untrusted_existing_directory_drops_the_line() {
        use uplink_proto::transport::windows::file_security;

        let temp = tempfile::tempdir().expect("temp dir");
        let directory = temp.path().join("logs");
        std::fs::create_dir_all(&directory).expect("create");
        let (owner, _) = file_security(&directory).expect("owner");
        if crate::secure_dir::trusted_directory_owner(&owner) {
            // An elevated test run owns what it creates as Administrators, so
            // there is nothing untrusted to assert against here.
            return;
        }

        assert!(
            ensure_directory(&directory, true).is_err(),
            "a directory owned by {owner} must not be written to by an elevated helper"
        );
        let audit = ConsentAudit {
            directory,
            secured: true,
        };
        audit.record(AuditEntry::refused("digest mismatch"));
        assert!(
            !audit.path().exists(),
            "no audit file may be created in an untrusted directory"
        );
        // ...and the unsecured (test) location still works, so the check is
        // the only thing that changed the answer.
        let ok = ConsentAudit::at(temp.path().join("plain"));
        ok.record(AuditEntry::refused("digest mismatch"));
        assert!(ok.path().is_file());
    }
}
