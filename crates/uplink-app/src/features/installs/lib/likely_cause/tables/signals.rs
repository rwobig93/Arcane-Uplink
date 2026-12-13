//! Linux signals (`signal(7)`, x86/ARM numbering) and service exit statuses (`systemd.exec(5)`).
//!
//! Sources: signal numbers and meanings from man7.org `signal(7)` standard signals table; exit
//! statuses 1, 200 (`EXIT_CHDIR`), 203 (`EXIT_EXEC`), 217 (`EXIT_USER`) and 226
//! (`EXIT_NAMESPACE`) from the "Process exit codes" section of man7.org `systemd.exec(5)`.
//! 137, 139 and 143 are not systemd codes: they are the shell and container convention of
//! 128 plus the signal number (9, 11 and 15 per `signal(7)`).

use super::{find, CodeEntry};

pub static SIGNALS: &[CodeEntry] = &[
    CodeEntry { code: 4, name: Some("SIGILL"), headline: "The program ran an illegal instruction", explanation: "The code uses an instruction the processor lacks or the program's memory was corrupted.", steps: &["Install a build that matches this processor", "Run a memory test if it happens in several programs"] },
    CodeEntry { code: 6, name: Some("SIGABRT"), headline: "The program aborted itself", explanation: "The program or a library it uses called abort(), typically after failing an internal check or detecting memory corruption.", steps: &["Read the error text printed just before the abort in the journal", "Update the program and its libraries"] },
    CodeEntry { code: 7, name: Some("SIGBUS"), headline: "The program made an invalid memory access", explanation: "A bus error: an unaligned access or a memory-mapped file that became unavailable, for example on a full or removed disk.", steps: &["Check free disk space and that mapped files still exist", "Update the program"] },
    CodeEntry { code: 8, name: Some("SIGFPE"), headline: "The program performed an invalid arithmetic operation", explanation: "Usually an integer division by zero, which is a program bug.", steps: &["Update the program", "Report the crash to its maintainers"] },
    CodeEntry { code: 9, name: Some("SIGKILL"), headline: "The program was killed and could not clean up", explanation: "SIGKILL cannot be caught. It is sent by the kernel out-of-memory killer, by an administrator or script, or by a service manager that gave up waiting.", steps: &["Check the journal for out-of-memory kills (journalctl -k | grep -i oom)", "Check whether a script, cron job or user ended the process"] },
    CodeEntry { code: 11, name: Some("SIGSEGV"), headline: "The program accessed memory it does not own", explanation: "A segmentation fault: invalid memory access, usually a bug in the program or one of its libraries.", steps: &["Update the program and its libraries", "Inspect the core dump with coredumpctl info or coredumpctl gdb", "Report the crash with the stack trace to the maintainers"] },
    CodeEntry { code: 13, name: Some("SIGPIPE"), headline: "The program wrote to a connection nobody was reading", explanation: "The other end of a pipe or socket closed while the program kept writing, and the program did not handle it.", steps: &["Check whether the program or service on the other end is running", "Update the program"] },
    CodeEntry { code: 15, name: Some("SIGTERM"), headline: "The program was asked to stop", explanation: "SIGTERM is the polite stop request, sent by systemd, a shutdown or a user. It is normally not a fault.", steps: &["Check whether a restart, shutdown or manual stop happened at that time"] },
];

pub fn signal(number: u32) -> Option<&'static CodeEntry> {
    find(SIGNALS, number)
}

/// The signal for `SIGSEGV`, `SEGV` or `11`.
pub fn signal_by_name(text: &str) -> Option<&'static CodeEntry> {
    let text = text.trim();
    if let Ok(number) = text.parse::<u32>() {
        return signal(number);
    }
    let upper = text.to_ascii_uppercase();
    let upper = upper.strip_prefix("SIG").unwrap_or(&upper);
    SIGNALS
        .iter()
        .find(|e| e.name.and_then(|n| n.strip_prefix("SIG")) == Some(upper))
}

/// Exit statuses of services. 128 plus a signal number is the shell convention for death by signal.
pub static EXIT_STATUSES: &[CodeEntry] = &[
    CodeEntry { code: 1, name: Some("FAILURE"), headline: "The service exited with a general failure", explanation: "Status 1 (EXIT_FAILURE) is the generic failure code. The service's own log says what went wrong.", steps: &["Read the service log (journalctl -u <unit>)", "Check the service's configuration"] },
    CodeEntry { code: 137, name: Some("SIGKILL"), headline: "The service was killed", explanation: "Status 137 means the process died from SIGKILL, most often the out-of-memory killer or a stop timeout.", steps: &["Check the journal for out-of-memory kills", "Raise the memory limit or reduce memory use"] },
    CodeEntry { code: 139, name: Some("SIGSEGV"), headline: "The service crashed with a segmentation fault", explanation: "Status 139 means the process died from SIGSEGV, a memory access bug.", steps: &["Inspect the core dump with coredumpctl", "Update the software"] },
    CodeEntry { code: 143, name: Some("SIGTERM"), headline: "The service was told to terminate", explanation: "Status 143 means the process ended from SIGTERM. That is normal for a stop or restart, and a fault only if nobody asked for it.", steps: &["Check whether a stop or restart was requested at that time"] },
    CodeEntry { code: 200, name: Some("CHDIR"), headline: "systemd could not change to the working directory", explanation: "The directory set by WorkingDirectory= does not exist or cannot be entered.", steps: &["Create the directory or fix WorkingDirectory= in the unit", "Check its permissions"] },
    CodeEntry { code: 203, name: Some("EXEC"), headline: "systemd could not run the program", explanation: "The ExecStart= command is missing, not executable, has the wrong architecture or a bad interpreter line.", steps: &["Check the path in ExecStart= and that the file exists", "Check it is executable (chmod +x) and not on a noexec mount", "Check the interpreter on the first line of a script"] },
    CodeEntry { code: 217, name: Some("USER"), headline: "systemd could not run the service as its user", explanation: "systemd failed to determine or change the user credentials for the service, for example because the account set with User= or Group= does not exist, or user namespacing (PrivateUsers=) could not be set up.", steps: &["Create the user or fix User= and Group= in the unit", "Check PrivateUsers= if the unit uses it"] },
    CodeEntry { code: 226, name: Some("NAMESPACE"), headline: "systemd could not set up the service sandbox", explanation: "A namespace or mount sandbox option in the unit failed, for example a path in ReadWritePaths= that does not exist.", steps: &["Check the paths in ReadWritePaths=, ReadOnlyPaths= and PrivateTmp= style options", "Read the journal lines just before the failure"] },
];

pub fn exit_status(code: u32) -> Option<&'static CodeEntry> {
    find(EXIT_STATUSES, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_are_sound() {
        super::super::assert_table_is_sound("signals", SIGNALS);
        super::super::assert_table_is_sound("exit statuses", EXIT_STATUSES);
    }

    #[test]
    fn signals_resolve_by_name_and_number() {
        for text in ["SIGSEGV", "segv", " 11 "] {
            assert_eq!(signal_by_name(text).unwrap().code, 11, "{text}");
        }
        assert!(signal_by_name("SIGWHATEVER").is_none());
    }
}
