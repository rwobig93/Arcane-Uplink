//! Short-lived elevated helpers the unelevated Windows app starts through a
//! UAC prompt, one per approved action.
//!
//! The helper validates its request inside the elevated process (arguments,
//! path shape before any filesystem call, digest, freshness, allow-list,
//! limits, safety policy), submits one `Act` to the agent over the normal
//! pipe and exits with a [`uplink_proto::elevated::HelperExit`] code, its only result channel. It
//! opens no listener, never writes or deletes the request file and is ended
//! by a watchdog after [`action::WATCHDOG`]. Off Windows it exits
//! `HelperExit::Unsupported`.

pub mod action;
pub mod audit;
pub mod request;
pub mod scan;

pub use scan::run_scan;

/// Characters that could end or forge an audit line: every `Cc` control plus
/// the Unicode line and paragraph separators.
pub(crate) fn breaks_a_log_line(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

/// Entry point of `uplink-agent elevated-action`; returns the exit code.
pub fn run_action(args: &[String]) -> u8 {
    #[cfg(windows)]
    {
        windows_entry::run(args)
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        uplink_proto::elevated::HelperExit::Unsupported.code()
    }
}

#[cfg(windows)]
mod windows_entry {
    use uplink_core::entity_policy::OsFlavor;
    use uplink_proto::elevated::{HelperExit, ACTION_SUBCOMMAND};

    use super::action::{ActionHelper, PipeAgentClient, SUBMIT_LIMIT, WATCHDOG};
    use super::audit::{AuditEntry, AuditSink, FileAudit};
    use super::request::FileRequestReader;
    use crate::actions::ActionPolicy;

    pub fn run(args: &[String]) -> u8 {
        start_watchdog();
        let audit = FileAudit::production();
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => return HelperExit::Failed.code(),
        };
        let policy = ActionPolicy::new(uplink_osops::env::HostPathEnv::system(), OsFlavor::Windows);
        let now_ms = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        let helper = ActionHelper {
            elevated: crate::elevation::is_process_elevated().unwrap_or(false),
            account: uplink_proto::transport::windows::current_process_user_sid().ok(),
            now_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
            reader: &FileRequestReader,
            policy: &policy,
            client: &PipeAgentClient,
            audit: &audit,
            submit_limit: SUBMIT_LIMIT,
        };
        runtime.block_on(helper.run(args)).code()
    }

    /// Ends the process with [`HelperExit::Failed`] whatever it is waiting on.
    fn start_watchdog() {
        std::thread::spawn(|| {
            std::thread::sleep(WATCHDOG);
            FileAudit::production().append(&AuditEntry {
                subcommand: ACTION_SUBCOMMAND.into(),
                outcome: "failed watchdog".into(),
                exit_code: HelperExit::Failed.code(),
                ..AuditEntry::default()
            });
            std::process::exit(i32::from(HelperExit::Failed.code()));
        });
    }
}
