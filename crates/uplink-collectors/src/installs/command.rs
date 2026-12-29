//! Running a package manager command that may never return: a lock held by
//! a stuck process, a daemon that does not answer.

use std::collections::HashMap;
use std::process::{Output, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use uplink_proto::installs::{PackageSourceKind, SourceAvailability, SourceStatus};

use crate::error::SourceError;

/// How long to wait for a killed command to be collected.
const REAP_LIMIT: Duration = Duration::from_secs(5);

/// One command that must finish, and close its output, within a time limit.
pub struct BoundedCommand {
    command: Command,
    limit: Duration,
}

impl BoundedCommand {
    pub fn new(command: Command, limit: Duration) -> Self {
        Self { command, limit }
    }

    /// On Linux the command and everything it started are killed on timeout,
    /// or when this future is dropped.
    pub async fn output(mut self) -> Result<Output, SourceError> {
        self.command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "linux")]
        self.command.process_group(0);
        let mut child = self.command.spawn()?;
        let group = ProcessGroup::of(&child);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let finished = tokio::time::timeout(self.limit, async {
            tokio::try_join!(child.wait(), drain(stdout), drain(stderr))
        })
        .await;
        match finished {
            Ok(result) => {
                let (status, stdout, stderr) = result?;
                group.release();
                Ok(Output {
                    status,
                    stdout,
                    stderr,
                })
            }
            Err(_) => {
                drop(group);
                let _ = child.start_kill();
                let _ = tokio::time::timeout(REAP_LIMIT, child.wait()).await;
                Err(SourceError::TimedOut(format!(
                    "no answer within {} seconds",
                    self.limit.as_secs()
                )))
            }
        }
    }
}

async fn drain(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// The process group a command leads; killed on drop unless released.
struct ProcessGroup(Option<u32>);

impl ProcessGroup {
    fn of(child: &Child) -> Self {
        Self(child.id())
    }

    fn release(mut self) {
        self.0 = None;
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(leader) = self.0.and_then(|id| libc::pid_t::try_from(id).ok()) {
            // SAFETY: signals only the group created for this command.
            unsafe {
                libc::killpg(leader, libc::SIGKILL);
            }
        }
    }
}

/// Sources whose last listing timed out, so their status can say so.
#[derive(Default)]
pub struct Stalls(Mutex<HashMap<PackageSourceKind, String>>);

impl Stalls {
    /// Takes note of one listing's outcome. Only a later success clears a
    /// timeout.
    pub fn record<T>(&self, kind: &PackageSourceKind, outcome: &Result<T, SourceError>) {
        let mut stalls = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match outcome {
            Ok(_) => {
                stalls.remove(kind);
            }
            Err(error @ SourceError::TimedOut(_)) => {
                stalls.insert(kind.clone(), error.to_string());
            }
            Err(_) => {}
        }
    }

    pub fn contains(&self, kind: &PackageSourceKind) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(kind)
    }

    /// `status`, degraded while its source is stalled.
    pub fn apply(&self, mut status: SourceStatus) -> SourceStatus {
        let stalls = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(reason) = stalls.get(&status.source) {
            status.availability = SourceAvailability::Degraded {
                reason: reason.clone(),
            };
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn hanging() -> Command {
        #[cfg(windows)]
        let (program, args) = ("ping", ["-n", "20", "127.0.0.1"].as_slice());
        #[cfg(not(windows))]
        let (program, args) = ("sleep", ["20"].as_slice());
        let mut command = Command::new(program);
        command.args(args);
        command
    }

    #[tokio::test]
    async fn a_command_that_never_returns_times_out() {
        let started = Instant::now();
        let result = BoundedCommand::new(hanging(), Duration::from_millis(500))
            .output()
            .await;
        assert!(
            matches!(result, Err(SourceError::TimedOut(_))),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// The shell's child keeps the output pipe open after the shell is gone.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_timeout_ends_the_commands_children_too() {
        let pid_file = std::env::temp_dir().join(format!("uplink-bounded-{}", std::process::id()));
        let mut pid = None;
        // On a busy computer the shell can be ended before it wrote the file.
        for limit in [500, 4_000, 15_000] {
            let mut command = Command::new("sh");
            command
                .args(["-c", "sleep 60 & echo $! > \"$0\"; wait"])
                .arg(&pid_file);
            let result = BoundedCommand::new(command, Duration::from_millis(limit))
                .output()
                .await;
            assert!(
                matches!(result, Err(SourceError::TimedOut(_))),
                "{result:?}"
            );
            let written = std::fs::read_to_string(&pid_file).unwrap_or_default();
            std::fs::remove_file(&pid_file).ok();
            pid = written.trim().parse::<u32>().ok();
            if pid.is_some() {
                break;
            }
        }
        let stat = format!("/proc/{}/stat", pid.expect("the shell started its child"));
        let ended = || std::fs::read_to_string(&stat).map_or(true, |stat| stat.contains(") Z "));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ended() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(ended(), "the child outlived the timeout");
    }

    #[tokio::test]
    async fn a_finished_command_returns_its_output() {
        #[cfg(windows)]
        let mut command = Command::new("cmd");
        #[cfg(windows)]
        command.args(["/C", "echo done"]);
        #[cfg(not(windows))]
        let mut command = Command::new("echo");
        #[cfg(not(windows))]
        command.arg("done");
        let output = BoundedCommand::new(command, Duration::from_secs(30))
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
    }

    #[test]
    fn a_timeout_degrades_the_source_until_it_answers() {
        let kind = PackageSourceKind::Flatpak;
        let status = SourceStatus {
            source: kind.clone(),
            availability: SourceAvailability::Available,
            live_changes: false,
        };
        let stalls = Stalls::default();
        stalls.record::<()>(&kind, &Err(SourceError::TimedOut("slow".into())));
        stalls.record::<()>(&kind, &Err(SourceError::Io("other".into())));
        assert!(matches!(
            stalls.apply(status.clone()).availability,
            SourceAvailability::Degraded { reason } if reason.contains("slow")
        ));
        assert!(stalls.contains(&kind));
        stalls.record(&kind, &Ok(()));
        assert_eq!(stalls.apply(status.clone()), status);
    }
}
