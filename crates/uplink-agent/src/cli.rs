//! Command-line parsing (dependency-free; the surface is tiny).

use std::path::PathBuf;

use uplink_proto::agent::LogLevel;

pub const USAGE: &str = "\
uplink-agent [COMMAND] [OPTIONS]

Commands:
  console      Run in the foreground as a normal process (default; development)
  service      Run under the service manager (Windows SCM / systemd Type=notify)
  install      Windows: install the agent as a LocalSystem service (elevated)
  uninstall    Windows: stop and remove the agent service (elevated)
  update-helper  Linux: install the staged, verified update (root; run only by
               arcane-uplink-update.service)
  elevated-consent  Windows: perform ONE user-approved, allow-listed action with
               this process's elevated token, then exit (item 19-8; launched by
               the app through UAC, never run by hand)
  help         Show this help

Options (console/service):
  --endpoint <PATH>       Pipe name or socket path (default: platform endpoint)
  --log-dir <DIR>         Log directory (default: per-OS location)
  --log-level <LEVEL>     error | warn | info | debug | trace (default: info)
  --socket-group <GROUP>  Unix socket group (service default: arcane-uplink)
  --data-dir <DIR>        Data directory override (default: per-OS location;
                          also settable via ARCANE_UPLINK_DATA_DIR, CLI wins)

Options (console only):
  --privileged            Run with PrivilegeMode::Privileged (ETW network
                          attribution, raw-socket reachability probing,
                          Linux SMART) instead of the console default of
                          Degraded. Requires a genuinely elevated process
                          (Administrator on Windows, root on Linux) - exits
                          with an error rather than silently degrading if the
                          process is not elevated. Shares the machine-wide
                          data root and pipe name with an installed service.

Options (install):
  --start                 Start the service after installing

Options (elevated-consent):
  --request <FILE>        Single-use file holding the request JSON. Only the
                          `<32 hex>.json` name the app itself mints is accepted;
                          any other path is refused before it is opened, read or
                          deleted, because this process is elevated
  --digest <SHA256>       64 lowercase hex characters: the sha256 of the exact
                          bytes the user approved. The helper performs the
                          request only if the file still hashes to this, so the
                          contents cannot be swapped after the UAC prompt";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub endpoint: Option<String>,
    pub log_dir: Option<PathBuf>,
    pub log_level: Option<LogLevel>,
    pub socket_group: Option<String>,
    pub data_dir: Option<PathBuf>,
    /// `console`-only; requests `PrivilegeMode::Privileged` instead of the
    /// console default of `Degraded`. See `elevation::require_privileged_elevation`
    /// for the guard that refuses this without a genuinely elevated process.
    pub privileged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Console(RunOptions),
    Service(RunOptions),
    Install {
        start: bool,
    },
    Uninstall,
    /// Linux root helper (`arcane-uplink-update.service`, item 12-4).
    UpdateHelper,
    /// Windows elevated consent helper (item 19-8). Launched by the app via
    /// `ShellExecuteExW` + `runas` after the user approves a UAC prompt;
    /// performs one allow-listed action and exits. Both arguments come from
    /// the command line the AppInfo service fixed at process creation, which
    /// is why the digest cannot be tampered with afterwards - see
    /// `consent::request`.
    ElevatedConsent {
        request: PathBuf,
        digest: String,
    },
    Help,
}

fn parse_level(value: &str) -> Result<LogLevel, String> {
    match value.to_ascii_lowercase().as_str() {
        "error" => Ok(LogLevel::Error),
        "warn" => Ok(LogLevel::Warn),
        "info" => Ok(LogLevel::Info),
        "debug" => Ok(LogLevel::Debug),
        "trace" => Ok(LogLevel::Trace),
        other => Err(format!("unknown log level '{other}'")),
    }
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<CliCommand, String> {
    let mut args = args.into_iter().peekable();
    let command = match args.peek().map(String::as_str) {
        Some(cmd) if !cmd.starts_with("--") => args.next(),
        _ => None,
    };

    match command.as_deref() {
        None | Some("console") | Some("service") => {
            let mut options = RunOptions::default();
            while let Some(flag) = args.next() {
                let mut value = || {
                    args.next()
                        .ok_or_else(|| format!("{flag} requires a value"))
                };
                match flag.as_str() {
                    "--endpoint" => options.endpoint = Some(value()?),
                    "--log-dir" => options.log_dir = Some(PathBuf::from(value()?)),
                    "--log-level" => options.log_level = Some(parse_level(&value()?)?),
                    "--socket-group" => options.socket_group = Some(value()?),
                    "--data-dir" => options.data_dir = Some(PathBuf::from(value()?)),
                    "--privileged" => options.privileged = true,
                    other => return Err(format!("unknown option '{other}'")),
                }
            }
            Ok(if command.as_deref() == Some("service") {
                if options.privileged {
                    return Err(
                        "--privileged is not supported for 'service' - service hosts already \
                         run PrivilegeMode::Privileged"
                            .to_string(),
                    );
                }
                CliCommand::Service(options)
            } else {
                CliCommand::Console(options)
            })
        }
        Some("install") => {
            let mut start = false;
            for flag in args {
                match flag.as_str() {
                    "--start" => start = true,
                    other => return Err(format!("unknown option '{other}'")),
                }
            }
            Ok(CliCommand::Install { start })
        }
        Some("uninstall") => match args.next() {
            None => Ok(CliCommand::Uninstall),
            Some(other) => Err(format!("unknown option '{other}'")),
        },
        Some("update-helper") => match args.next() {
            None => Ok(CliCommand::UpdateHelper),
            Some(other) => Err(format!("unknown option '{other}'")),
        },
        Some("elevated-consent") => {
            let mut request: Option<PathBuf> = None;
            let mut digest: Option<String> = None;
            while let Some(flag) = args.next() {
                let mut value = || {
                    args.next()
                        .ok_or_else(|| format!("{flag} requires a value"))
                };
                match flag.as_str() {
                    "--request" => request = Some(PathBuf::from(value()?)),
                    "--digest" => digest = Some(value()?),
                    other => return Err(format!("unknown option '{other}'")),
                }
            }
            match (request, digest) {
                (Some(request), Some(digest)) => {
                    Ok(CliCommand::ElevatedConsent { request, digest })
                }
                _ => Err(
                    "elevated-consent requires --request <FILE> and --digest <SHA256>".to_string(),
                ),
            }
        }
        Some("help") | Some("-h") => Ok(CliCommand::Help),
        Some(other) => Err(format!("unknown command '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn defaults_to_console() {
        assert_eq!(
            parse(args(&[])).unwrap(),
            CliCommand::Console(RunOptions::default())
        );
    }

    #[test]
    fn parses_run_options() {
        let parsed = parse(args(&[
            "service",
            "--endpoint",
            "/tmp/a.sock",
            "--log-level",
            "debug",
            "--socket-group",
            "g",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            CliCommand::Service(RunOptions {
                endpoint: Some("/tmp/a.sock".into()),
                log_dir: None,
                log_level: Some(LogLevel::Debug),
                socket_group: Some("g".into()),
                data_dir: None,
                privileged: false,
            })
        );
        assert!(matches!(
            parse(args(&["--endpoint", "x"])).unwrap(),
            CliCommand::Console(_)
        ));
    }

    #[test]
    fn parses_data_dir() {
        let parsed = parse(args(&["console", "--data-dir", "/tmp/uplink-data"])).unwrap();
        assert_eq!(
            parsed,
            CliCommand::Console(RunOptions {
                data_dir: Some("/tmp/uplink-data".into()),
                ..RunOptions::default()
            })
        );
    }

    #[test]
    fn rejects_unknown_input() {
        assert!(parse(args(&["bogus"])).is_err());
        assert!(parse(args(&["console", "--nope"])).is_err());
        assert!(parse(args(&["console", "--endpoint"])).is_err());
        assert!(parse(args(&["install", "--now"])).is_err());
        assert_eq!(
            parse(args(&["update-helper"])).unwrap(),
            CliCommand::UpdateHelper
        );
        assert!(parse(args(&["update-helper", "--request", "/tmp/x"])).is_err());
        assert_eq!(
            parse(args(&["install", "--start"])).unwrap(),
            CliCommand::Install { start: true }
        );
    }

    /// The invariant this change is most likely to break: absent
    /// `--privileged`, console stays `Degraded` (i.e. `privileged: false`).
    #[test]
    fn console_defaults_to_unprivileged() {
        assert_eq!(
            parse(args(&[])).unwrap(),
            CliCommand::Console(RunOptions::default())
        );
        assert!(!matches!(
            parse(args(&[])).unwrap(),
            CliCommand::Console(RunOptions {
                privileged: true,
                ..
            })
        ));
        assert_eq!(
            parse(args(&["console"])).unwrap(),
            CliCommand::Console(RunOptions::default())
        );
    }

    #[test]
    fn parses_privileged_for_console_only() {
        assert_eq!(
            parse(args(&["console", "--privileged"])).unwrap(),
            CliCommand::Console(RunOptions {
                privileged: true,
                ..RunOptions::default()
            })
        );
        // No leading command name defaults to console; must also accept it.
        assert_eq!(
            parse(args(&["--privileged"])).unwrap(),
            CliCommand::Console(RunOptions {
                privileged: true,
                ..RunOptions::default()
            })
        );
    }

    /// Item 19-8. Both arguments are mandatory: without the digest there is
    /// nothing binding the request file to the launch the user approved, so a
    /// partially specified invocation must not fall back to "just read the
    /// file".
    #[test]
    fn parses_elevated_consent_and_requires_both_arguments() {
        assert_eq!(
            parse(args(&[
                "elevated-consent",
                "--request",
                r"C:\Users\u\AppData\Local\Temp\r.json",
                "--digest",
                "abc123",
            ]))
            .unwrap(),
            CliCommand::ElevatedConsent {
                request: PathBuf::from(r"C:\Users\u\AppData\Local\Temp\r.json"),
                digest: "abc123".to_string(),
            }
        );
        assert!(parse(args(&["elevated-consent"])).is_err());
        assert!(parse(args(&["elevated-consent", "--request", "r.json"])).is_err());
        assert!(parse(args(&["elevated-consent", "--digest", "abc"])).is_err());
        assert!(parse(args(&["elevated-consent", "--request"])).is_err());
        assert!(parse(args(&[
            "elevated-consent",
            "--request",
            "r.json",
            "--digest",
            "abc",
            "--run-as",
            "SYSTEM",
        ]))
        .is_err());
    }

    #[test]
    fn rejects_privileged_for_service_install_uninstall() {
        assert!(parse(args(&["service", "--privileged"])).is_err());
        assert!(parse(args(&["install", "--privileged"])).is_err());
        assert!(parse(args(&["uninstall", "--privileged"])).is_err());
    }
}
