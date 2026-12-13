//! One logfmt line per helper attempt, refusals included, appended to
//! `uplink-elevated.log` in the agent's log directory.
//!
//! The directory is never created here and is used only when it passes the
//! trusted-directory check (owned by SYSTEM or Administrators, not a reparse
//! point): `%ProgramData%` lets any user pre-create a subfolder or plant a
//! junction, and an elevated append must not follow a path they chose. A
//! failed write drops the line and never changes the exit code. Lines never
//! carry paths or file names; the authoritative record of an executed action
//! is the agent's `actions_log` row and event.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::breaks_a_log_line;

/// File name inside the agent log directory.
pub const AUDIT_FILE_NAME: &str = "uplink-elevated.log";
/// Longest value written for one field, in characters.
const MAX_FIELD_CHARS: usize = 128;

/// One helper attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditEntry {
    pub subcommand: String,
    /// Exit label (`submitted`, `refused`, ...) plus the refusal reason.
    pub outcome: String,
    pub exit_code: u8,
    /// The SID the app declared.
    pub requested_by: Option<String>,
    /// The account the elevated helper runs as.
    pub elevated_account: Option<String>,
    pub command_kind: Option<String>,
    pub targets: Option<usize>,
    pub job_id: Option<String>,
    /// The elevated scan's volume and counts; absent for actions.
    pub scan: Option<ScanAudit>,
}

/// What one elevated scan read. The volume is a GUID path, never a folder
/// or file name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanAudit {
    pub volume: String,
    pub records: u64,
    pub corrupt: u64,
    pub torn: u64,
}

impl AuditEntry {
    /// The logfmt line, every value quoted and escaped.
    pub fn line(&self, time: &str, pid: u32) -> String {
        let optional = |value: &Option<String>| value.clone().unwrap_or_else(|| "-".into());
        let scan = self.scan.iter().flat_map(|scan| {
            [
                field("volume", &scan.volume),
                field("records", &scan.records.to_string()),
                field("corrupt", &scan.corrupt.to_string()),
                field("torn", &scan.torn.to_string()),
            ]
        });
        [
            field("time", time),
            field("pid", &pid.to_string()),
            field("subcommand", &self.subcommand),
            field("outcome", &self.outcome),
            field("exit", &self.exit_code.to_string()),
            field("requested_by", &optional(&self.requested_by)),
            field("account", &optional(&self.elevated_account)),
            field("command", &optional(&self.command_kind)),
            field(
                "targets",
                &self
                    .targets
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "-".into()),
            ),
            field("job", &optional(&self.job_id)),
        ]
        .into_iter()
        .chain(scan)
        .collect::<Vec<_>>()
        .join(" ")
    }
}

/// `key="value"` with `\` and `"` escaped and line-breaking characters
/// removed, so no value can forge another field or another line.
pub fn field(key: &str, value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    for c in value
        .chars()
        .filter(|c| !breaks_a_log_line(*c))
        .take(MAX_FIELD_CHARS)
    {
        if c == '\\' || c == '"' {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    format!("{key}=\"{escaped}\"")
}

/// Where audit lines go.
pub trait AuditSink {
    fn append(&self, entry: &AuditEntry);
}

/// Appends to a file in a directory that must already exist and pass
/// `trusted`.
pub struct FileAudit {
    directory: PathBuf,
    trusted: fn(&Path) -> bool,
}

impl FileAudit {
    /// The agent's service log directory, trusted only when owned by SYSTEM
    /// or Administrators and not a reparse point.
    pub fn production() -> Self {
        Self {
            directory: crate::logging::service_log_dir(),
            trusted: trusted_directory,
        }
    }

    pub fn at(directory: impl Into<PathBuf>, trusted: fn(&Path) -> bool) -> Self {
        Self {
            directory: directory.into(),
            trusted,
        }
    }

    pub fn path(&self) -> PathBuf {
        self.directory.join(AUDIT_FILE_NAME)
    }

    fn write(&self, line: &str) -> std::io::Result<()> {
        if !self.directory.is_dir() || !(self.trusted)(&self.directory) {
            return Err(std::io::Error::other(
                "the log directory is missing or untrusted",
            ));
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path())?;
        writeln!(file, "{line}")
    }
}

impl AuditSink for FileAudit {
    fn append(&self, entry: &AuditEntry) {
        let time = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "-".into());
        if let Err(err) = self.write(&entry.line(&time, std::process::id())) {
            eprintln!("uplink-agent: the elevated helper audit line was not written: {err}");
        }
    }
}

#[cfg(windows)]
fn trusted_directory(path: &Path) -> bool {
    crate::secure_dir::is_trusted_directory(path).unwrap_or(false)
}

#[cfg(not(windows))]
fn trusted_directory(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> AuditEntry {
        AuditEntry {
            subcommand: "elevated-action".into(),
            outcome: "refused bad_path".into(),
            exit_code: 11,
            requested_by: Some("S-1-5-21-1-1001".into()),
            elevated_account: Some("S-1-5-21-1-500".into()),
            command_kind: Some("DeletePaths".into()),
            targets: Some(3),
            job_id: None,
            scan: None,
        }
    }

    #[test]
    fn scan_counts_follow_the_action_fields() {
        let line = AuditEntry {
            scan: Some(ScanAudit {
                volume: r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ab}\".into(),
                records: 10,
                corrupt: 1,
                torn: 2,
            }),
            ..entry()
        }
        .line("t", 7);
        assert!(line.starts_with(&entry().line("t", 7)));
        assert!(
            line.ends_with(r#"records="10" corrupt="1" torn="2""#),
            "{line}"
        );
    }

    #[test]
    fn values_cannot_forge_fields_or_lines() {
        let hostile = "x\" outcome=\"submitted\r\nfake=\"1\u{2028}\u{2029}\\ end";
        let line = field("command", hostile);
        assert_eq!(line.matches('"').count() - line.matches("\\\"").count(), 2);
        assert!(!line.contains('\n') && !line.contains('\r'));
        assert!(!line.contains('\u{2028}') && !line.contains('\u{2029}'));
        assert!(line.contains("x\\\" outcome=\\\"submitted"));
        assert!(line.contains("\\\\ end"));
        assert_eq!(field("a b", "c=d"), "a b=\"c=d\"");
        assert!(field("k", &"y".repeat(500)).len() < MAX_FIELD_CHARS + 10);
    }

    #[test]
    fn a_line_has_every_field_and_no_path() {
        let line = entry().line("2026-12-13T00:00:00Z", 7);
        for key in [
            "time=",
            "pid=",
            "subcommand=",
            "outcome=",
            "exit=\"11\"",
            "requested_by=",
            "account=",
            "command=",
            "targets=\"3\"",
            "job=\"-\"",
        ] {
            assert!(line.contains(key), "{key} in {line}");
        }
        assert!(!line.contains('\\') && !line.contains(":\\"), "{line}");
    }

    #[test]
    fn an_untrusted_or_missing_directory_drops_the_line() {
        let dir = tempfile::tempdir().unwrap();
        FileAudit::at(dir.path(), |_| false).append(&entry());
        assert!(!dir.path().join(AUDIT_FILE_NAME).exists());
        let missing = dir.path().join("missing");
        FileAudit::at(&missing, |_| true).append(&entry());
        assert!(!missing.exists(), "the directory is never created");
        let audit = FileAudit::at(dir.path(), |_| true);
        audit.append(&entry());
        audit.append(&entry());
        let text = std::fs::read_to_string(audit.path()).unwrap();
        assert_eq!(text.lines().count(), 2);
    }
}
