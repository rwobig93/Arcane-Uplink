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
  help         Show this help

Options (console/service):
  --endpoint <PATH>       Pipe name or socket path (default: platform endpoint)
  --log-dir <DIR>         Log directory (default: per-OS location)
  --log-level <LEVEL>     error | warn | info | debug | trace (default: info)
  --socket-group <GROUP>  Unix socket group (service default: arcane-uplink)
  --data-dir <DIR>        Data directory override (default: per-OS location;
                          also settable via ARCANE_UPLINK_DATA_DIR, CLI wins)

Options (install):
  --start                 Start the service after installing";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub endpoint: Option<String>,
    pub log_dir: Option<PathBuf>,
    pub log_level: Option<LogLevel>,
    pub socket_group: Option<String>,
    pub data_dir: Option<PathBuf>,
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
                    other => return Err(format!("unknown option '{other}'")),
                }
            }
            Ok(if command.as_deref() == Some("service") {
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
}
