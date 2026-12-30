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
  elevated-action  Windows: submit one approved entity action (started by the
               app through a UAC prompt; --request <PATH> --digest <SHA256>)
  elevated-scan  Windows: read one NTFS drive's file table for a fast scan
               (started by the app through a UAC prompt; --request <PATH>
               --digest <SHA256>)
  act-helper   Linux: perform one entity action for the agent (root; run only
               by arcane-uplink-act.socket, connection on stdin)
  smart-helper  Linux: report disk health to the agent (root; run only by
               arcane-uplink-smart.socket, connection on stdin)
  disk-setup-helper  Linux: install and turn on what disk health needs (root;
               run only by arcane-uplink-disk-setup.service)
  version      Print the version (the Windows installer checks it)
  help         Show this help

Options (console/service):
  --endpoint <PATH>       Pipe name or socket path (default: platform endpoint)
  --log-dir <DIR>         Log directory (default: per-OS location)
  --log-level <LEVEL>     error | warn | info | debug | trace (default: info)
  --socket-group <GROUP>  Unix socket group (service default: arcane-uplink)
  --data-dir <DIR>        Data directory override (default: per-OS location;
                          also settable via ARCANE_UPLINK_DATA_DIR for
                         non-privileged agents, CLI wins)

Options (console only):
  --privileged            Run with PrivilegeMode::Privileged (ETW network
                          attribution, raw-socket reachability probing)
                          instead of the console default of Degraded.
                          Requires a genuinely elevated process
                          (Administrator on Windows, root on Linux) - exits
                          with an error rather than silently degrading if the
                          process is not elevated. Without --data-dir it shares
                          the machine-wide data root with an installed service.
  --demo                  Serve fixed, fictional host data instead of
                          collecting from this machine (documentation
                          screenshots). Needs a build with the demo-data
                          feature and --data-dir; incompatible with
                          --privileged.

Options (install):
  --start                 Start the service after installing";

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
    /// `console`-only; serves the fictional demo data set. Requires
    /// `data_dir`, so a real store is never written to.
    pub demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Console(RunOptions),
    Service(RunOptions),
    Install {
        start: bool,
    },
    Uninstall,
    /// Linux root helper (`arcane-uplink-update.service`).
    UpdateHelper,
    /// Windows per-action UAC helper; the arguments are validated by
    /// `elevated::request::HelperArgs` inside the elevated process.
    ElevatedAction(Vec<String>),
    /// Windows elevated MFT scan helper; validated like `ElevatedAction`.
    ElevatedScan(Vec<String>),
    /// Linux root action helper (`arcane-uplink-act@.service`).
    ActHelper,
    /// Linux root disk health helper (`arcane-uplink-smart@.service`).
    SmartHelper,
    /// Linux root disk health setup (`arcane-uplink-disk-setup.service`).
    DiskSetupHelper,
    Version,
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
                    "--demo" => options.demo = true,
                    other => return Err(format!("unknown option '{other}'")),
                }
            }
            if options.demo {
                if command.as_deref() == Some("service") {
                    return Err("--demo is only supported for 'console'".to_string());
                }
                if options.privileged {
                    return Err("--demo cannot be combined with --privileged".to_string());
                }
                if options.data_dir.is_none() {
                    return Err(
                        "--demo requires --data-dir, so a real store is never written to"
                            .to_string(),
                    );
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
        Some("elevated-action") => Ok(CliCommand::ElevatedAction(args.collect())),
        Some("elevated-scan") => Ok(CliCommand::ElevatedScan(args.collect())),
        Some("act-helper") => match args.next() {
            None => Ok(CliCommand::ActHelper),
            Some(other) => Err(format!("unknown option '{other}'")),
        },
        Some("smart-helper") => match args.next() {
            None => Ok(CliCommand::SmartHelper),
            Some(other) => Err(format!("unknown option '{other}'")),
        },
        Some("disk-setup-helper") => match args.next() {
            None => Ok(CliCommand::DiskSetupHelper),
            Some(other) => Err(format!("unknown option '{other}'")),
        },
        Some("version") => match args.next() {
            None => Ok(CliCommand::Version),
            Some(other) => Err(format!("unknown option '{other}'")),
        },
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
                demo: false,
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

    #[test]
    fn parses_demo_with_a_data_dir() {
        assert_eq!(
            parse(args(&["console", "--demo", "--data-dir", "/tmp/demo"])).unwrap(),
            CliCommand::Console(RunOptions {
                demo: true,
                data_dir: Some("/tmp/demo".into()),
                ..RunOptions::default()
            })
        );
    }

    #[test]
    fn demo_refuses_a_real_store_privilege_and_the_service() {
        assert!(parse(args(&["console", "--demo"])).is_err());
        assert!(parse(args(&["--demo", "--privileged", "--data-dir", "/tmp/d"])).is_err());
        assert!(parse(args(&["service", "--demo", "--data-dir", "/tmp/d"])).is_err());
        assert!(parse(args(&["install", "--demo"])).is_err());
    }

    #[test]
    fn elevated_consent_is_an_unknown_command() {
        assert!(parse(args(&["elevated-consent"])).is_err());
        assert!(parse(args(&[
            "elevated-consent",
            "--request",
            "r.json",
            "--digest",
            "abc"
        ]))
        .is_err());
    }

    #[test]
    fn version_takes_no_arguments() {
        assert_eq!(parse(args(&["version"])).unwrap(), CliCommand::Version);
        assert!(parse(args(&["version", "--x"])).is_err());
    }

    #[test]
    fn act_helper_takes_no_arguments() {
        assert_eq!(parse(args(&["act-helper"])).unwrap(), CliCommand::ActHelper);
        assert!(parse(args(&["act-helper", "--request", "x"])).is_err());
    }

    #[test]
    fn smart_helper_takes_no_arguments() {
        assert_eq!(
            parse(args(&["smart-helper"])).unwrap(),
            CliCommand::SmartHelper
        );
        assert!(parse(args(&["smart-helper", "/dev/sda"])).is_err());
    }

    #[test]
    fn disk_setup_helper_takes_no_arguments() {
        assert_eq!(
            parse(args(&["disk-setup-helper"])).unwrap(),
            CliCommand::DiskSetupHelper
        );
        assert!(parse(args(&["disk-setup-helper", "bash"])).is_err());
    }

    #[test]
    fn elevated_action_passes_its_arguments_through_unchecked() {
        assert_eq!(
            parse(args(&["elevated-action", "--request", "r", "--x"])).unwrap(),
            CliCommand::ElevatedAction(vec!["--request".into(), "r".into(), "--x".into()])
        );
    }

    #[test]
    fn elevated_scan_passes_its_arguments_through_unchecked() {
        assert_eq!(
            parse(args(&["elevated-scan", "--digest", "d", "--y"])).unwrap(),
            CliCommand::ElevatedScan(vec!["--digest".into(), "d".into(), "--y".into()])
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn elevated_action_is_unsupported_off_windows() {
        assert_eq!(
            crate::elevated::run_action(&[]),
            uplink_proto::elevated::HelperExit::Unsupported.code()
        );
    }

    #[test]
    fn rejects_privileged_for_service_install_uninstall() {
        assert!(parse(args(&["service", "--privileged"])).is_err());
        assert!(parse(args(&["install", "--privileged"])).is_err());
        assert!(parse(args(&["uninstall", "--privileged"])).is_err());
    }
}
