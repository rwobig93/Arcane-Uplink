//! In-the-moment elevation consent (item 19-8): the short-lived elevated
//! helper behind `uplink-agent elevated-consent`.
//!
//! # Status: inert since item 20-13
//!
//! The helper's only use was reachability `UpsertTarget`, which item 20-13
//! reclassified so any interactive user may run it without elevation. Its
//! allow-list ([`request::ALLOWED_COMMANDS`]) is now empty and its class
//! check admits only `Privileged` commands, none of which it can decode, so
//! it performs nothing. The code is kept rather than deleted inside a
//! security-boundary change; removing it (and the app side,
//! `ui/src-tauri/src/elevation/`) is a `BACKLOG.md` item. The rest of this
//! page describes the mechanism as built.
//!
//! # Why this exists
//!
//! `ConsentGate::check` (`uplink_collectors::reachability::consent`, review
//! finding F4) requires the *connecting client's* impersonated token to be
//! SYSTEM or an elevated administrator for every `Egress`-classified
//! `Configure` command. That token belongs to whichever process opened the
//! named pipe, so nothing the agent does to its own token can satisfy it and
//! a connection cannot be elevated after it is made. The only way to present
//! an elevated token is for an *elevated process* to make the call.
//!
//! So the unelevated app asks Windows to launch this binary elevated
//! (`ShellExecuteExW` + `runas`, `ui/src-tauri/src/elevation/`), the UAC
//! prompt *is* the user's consent, and this helper performs exactly one
//! allow-listed action and exits. It is the Windows equivalent of the polkit
//! `auth_admin` prompt Linux already gets per request - which is why the
//! helper refuses to run at all on Linux.
//!
//! # What this does NOT do
//!
//! [`ConsentGate`] is untouched. Consent becomes *obtainable*, never
//! optional: no command is reclassified, there is no "trusted caller"
//! bypass, and nothing is cached or reused - one UAC prompt performs one
//! action and the process exits.
//!
//! # The security surface
//!
//! The helper runs elevated and does what it is told, so **what it accepts is
//! the whole security surface**. That is [`request::ALLOWED_COMMANDS`],
//! enforced in [`request::ElevatedRequest::approve`] *inside the elevated
//! process*. Validation the unelevated caller performs is UX only and is
//! never trusted here.
//!
//! # How the request reaches the helper, and why it cannot be swapped
//!
//! The app writes the request as JSON into a single-use file in its own
//! per-user temp directory and passes **the sha256 of those exact bytes** on
//! the elevated child's command line. The command line is copied into the new
//! process by the kernel when the AppInfo service creates it, after the user
//! approves; no other process can read or rewrite it afterwards (a medium
//! integrity process cannot open a high integrity one for `PROCESS_VM_READ`
//! or `PROCESS_VM_WRITE`). The helper therefore performs a request only if
//! its bytes hash to the digest that was fixed at the approved launch, which
//! closes the time-of-check-to-time-of-use hole a bare "read the file after
//! the prompt" design would have: another local process may freely overwrite
//! or delete the file, but it cannot make the helper act on its contents.
//!
//! The digest is not a secret, so nothing sensitive is placed on a command
//! line (process creation telemetry included) - see
//! `docs/security/privilege-boundary-review.md`, "In-the-moment elevation
//! consent".

pub mod audit;
pub mod helper;
pub mod request;

/// Characters that must never survive into an audit field.
///
/// `char::is_control` is Unicode category `Cc` only, which leaves U+2028
/// (LINE SEPARATOR, `Zl`) and U+2029 (PARAGRAPH SEPARATOR, `Zp`) intact.
/// Neither terminates a line for `str::lines`, but both do for several
/// JavaScript-based log viewers, so a crafted target id carrying one could
/// still appear to open a fresh audit row in the tool an operator actually
/// reads the log with. Both are treated exactly like a newline here.
pub(crate) fn breaks_a_log_line(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

#[cfg(test)]
mod tests {
    use super::breaks_a_log_line;

    #[test]
    fn unicode_line_separators_count_as_line_breaks() {
        for c in ['\n', '\r', '\u{2028}', '\u{2029}', '\u{0085}'] {
            assert!(breaks_a_log_line(c), "{c:?} must not survive into a field");
        }
        for c in ['a', ' ', '=', '"', '\u{00a0}'] {
            assert!(!breaks_a_log_line(c), "{c:?} is ordinary text");
        }
    }
}
