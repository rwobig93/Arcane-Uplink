//! Shell-command abstraction so backends that shell out (`zypper`'s `rpm
//! -qa`, `flatpak list`, `rpm-ostree status --json`) can be unit-tested
//! against fixed fixture output instead of a live system.

use std::time::Duration;

use async_trait::async_trait;

use crate::error::SourceError;
use crate::installs::command::BoundedCommand;

/// Listing every package or reading a long journal takes seconds, or a few
/// minutes on a busy machine with a slow disk and a cold cache. A shorter
/// limit would leave such a machine never listed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Runs an external command and returns its stdout as a `String`.
#[async_trait]
pub trait CommandRunner: Send + Sync {
    async fn run(&self, program: &str, args: &[&str]) -> Result<String, SourceError>;
}

/// Runs real OS commands via `tokio::process::Command`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

#[async_trait]
impl CommandRunner for SystemCommandRunner {
    async fn run(&self, program: &str, args: &[&str]) -> Result<String, SourceError> {
        let mut command = tokio::process::Command::new(program);
        command.args(args);
        let output = BoundedCommand::new(command, COMMAND_TIMEOUT)
            .output()
            .await
            .map_err(|err| match err {
                SourceError::TimedOut(reason) => {
                    SourceError::TimedOut(format!("`{program} {}`: {reason}", args.join(" ")))
                }
                other => other,
            })?;
        if !output.status.success() {
            return Err(SourceError::Unavailable(format!(
                "`{program} {}` exited with {}: {}",
                args.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Whether `program` is on `$PATH`, used by `detect()` implementations.
pub fn command_exists(program: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

#[cfg(test)]
/// Fixed-output runner for tests: maps `"program arg1 arg2"` to canned
/// stdout, so backend parsers are exercised without touching a live system.
pub struct FixedCommandRunner {
    outputs: std::collections::HashMap<String, String>,
}

#[cfg(test)]
impl FixedCommandRunner {
    pub fn new() -> Self {
        Self {
            outputs: std::collections::HashMap::new(),
        }
    }

    pub fn with(mut self, invocation: impl Into<String>, output: impl Into<String>) -> Self {
        self.outputs.insert(invocation.into(), output.into());
        self
    }
}

#[cfg(test)]
#[async_trait]
impl CommandRunner for FixedCommandRunner {
    async fn run(&self, program: &str, args: &[&str]) -> Result<String, SourceError> {
        let key = format!("{program} {}", args.join(" "));
        self.outputs
            .get(&key)
            .cloned()
            .ok_or_else(|| SourceError::Unavailable(format!("no fixture for `{key}`")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fixed_runner_returns_canned_output() {
        let runner = FixedCommandRunner::new().with("rpm -qa", "vim-8.2\n");
        assert_eq!(runner.run("rpm", &["-qa"]).await.unwrap(), "vim-8.2\n");
        assert!(runner.run("rpm", &["-qi"]).await.is_err());
    }
}
