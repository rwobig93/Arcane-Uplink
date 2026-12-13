//! Services and the folders they use: Windows services and drivers from
//! the registry, Linux systemd units from `systemctl show`.

use std::io::{BufRead, BufReader, Read};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServiceKind {
    Service,
    Driver,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLocation {
    /// The service or unit name (without `.service`).
    pub name: String,
    pub display_name: String,
    /// The program or driver file, or for a shared-host Windows service the
    /// DLL it runs.
    pub binary: Option<String>,
    /// Folders the service keeps data in.
    pub data_dirs: Vec<String>,
    pub kind: ServiceKind,
}

/// Every service found. `partial` is set when the listing stopped at its
/// time limit; `error` when no list could be read at all.
#[derive(Debug, Clone, Default)]
pub struct ServiceLocations {
    pub services: Vec<ServiceLocation>,
    pub partial: bool,
    pub error: Option<String>,
}

/// The overall limit for listing Linux units.
pub const UNIT_TIMEOUT: Duration = Duration::from_secs(5);

impl ServiceLocations {
    /// Blocking. Reads what any user may read; never needs elevation.
    pub fn load() -> Self {
        #[cfg(windows)]
        {
            super::services_windows::load()
        }
        #[cfg(target_os = "linux")]
        {
            super::services_linux::load(UNIT_TIMEOUT)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Self {
                error: Some("Services are not listed on this system".into()),
                ..Self::default()
            }
        }
    }
}

/// The program a Windows `ImagePath` starts, expanded to an absolute path.
/// Handles quotes, arguments, `%SystemRoot%`, `\SystemRoot\`, `\??\` and
/// `System32\drivers\x.sys` relative paths. An unquoted path with spaces
/// is cut at the longest prefix `exists` accepts, else after the first
/// token ending in `.exe`, `.sys` or `.dll`.
pub fn parse_image_path(
    raw: &str,
    system_root: &str,
    exists: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let end = rest.find('"').unwrap_or(rest.len());
        return Some(expand_system_path(&rest[..end], system_root)).filter(|p| !p.is_empty());
    }
    let tokens: Vec<&str> = raw.split(' ').collect();
    for take in (1..=tokens.len()).rev() {
        let candidate = expand_system_path(&tokens[..take].join(" "), system_root);
        if exists(&candidate) {
            return Some(candidate);
        }
    }
    let binary_end = tokens.iter().position(|token| {
        let lower = token.to_ascii_lowercase();
        [".exe", ".sys", ".dll"]
            .iter()
            .any(|ext| lower.ends_with(ext))
    });
    let take = binary_end.map_or(1, |index| index + 1);
    Some(expand_system_path(&tokens[..take].join(" "), system_root))
}

fn expand_system_path(path: &str, system_root: &str) -> String {
    let root = system_root.trim_end_matches('\\');
    let lower = path.to_ascii_lowercase();
    for variable in ["%systemroot%", "%windir%"] {
        if lower.starts_with(variable) {
            return format!("{root}{}", &path[variable.len()..]);
        }
    }
    if lower.starts_with(r"\systemroot\") {
        return format!("{root}{}", &path[r"\SystemRoot".len()..]);
    }
    if let Some(rest) = path.strip_prefix(r"\??\") {
        return rest.to_string();
    }
    let bytes = path.as_bytes();
    let absolute = path.starts_with('\\') || (bytes.len() >= 2 && bytes[1] == b':');
    if absolute {
        path.to_string()
    } else {
        format!(r"{root}\{path}")
    }
}

/// Folders of daemons that declare none in their unit.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const KNOWN_DAEMON_DIRS: &[(&str, &str)] = &[
    ("docker", "/var/lib/docker"),
    ("containerd", "/var/lib/containerd"),
    ("libvirtd", "/var/lib/libvirt"),
    ("mysql", "/var/lib/mysql"),
    ("mysqld", "/var/lib/mysql"),
    ("mariadb", "/var/lib/mysql"),
    ("postgresql", "/var/lib/postgresql"),
];

/// The properties `systemctl show` is asked for.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const UNIT_PROPERTIES: &str =
    "Id,Description,ExecStart,StateDirectory,CacheDirectory,LogsDirectory,ConfigurationDirectory";

/// One unit's `Key=Value` block from `systemctl show`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn unit_from_block(lines: &[String]) -> Option<ServiceLocation> {
    let mut location = ServiceLocation {
        name: String::new(),
        display_name: String::new(),
        binary: None,
        data_dirs: Vec::new(),
        kind: ServiceKind::Service,
    };
    for line in lines {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let base = match key {
            "Id" => {
                location.name = value.strip_suffix(".service").unwrap_or(value).to_string();
                continue;
            }
            "Description" => {
                location.display_name = value.to_string();
                continue;
            }
            "ExecStart" => {
                location.binary = value
                    .split(';')
                    .filter_map(|part| {
                        part.trim()
                            .trim_start_matches('{')
                            .trim()
                            .strip_prefix("path=")
                    })
                    .map(|path| path.trim().to_string())
                    .find(|path| !path.is_empty());
                continue;
            }
            "StateDirectory" => "/var/lib",
            "CacheDirectory" => "/var/cache",
            "LogsDirectory" => "/var/log",
            "ConfigurationDirectory" => "/etc",
            _ => continue,
        };
        for name in value.split_whitespace() {
            location.data_dirs.push(format!("{base}/{name}"));
        }
    }
    if location.name.is_empty() {
        return None;
    }
    let family = location.name.split('@').next().unwrap_or_default();
    for (daemon, dir) in KNOWN_DAEMON_DIRS {
        if family == *daemon && !location.data_dirs.iter().any(|d| d == dir) {
            location.data_dirs.push((*dir).to_string());
        }
    }
    if location.display_name.is_empty() {
        location.display_name = location.name.clone();
    }
    Some(location)
}

/// Reads `systemctl show` output until it ends or `timeout` passes; on
/// timeout returns the complete blocks read so far with `partial` set.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn collect_units<R: Read + Send + 'static>(
    reader: R,
    timeout: Duration,
) -> (Vec<ServiceLocation>, bool) {
    let (sender, receiver) = crossbeam_channel::bounded::<String>(1024);
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let mut units = Vec::new();
    let mut block = Vec::new();
    loop {
        match receiver.recv_deadline(deadline) {
            Ok(line) if line.is_empty() => {
                units.extend(unit_from_block(&block));
                block.clear();
            }
            Ok(line) => block.push(line),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                units.extend(unit_from_block(&block));
                return (units, false);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => return (units, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r"C:\Windows";

    fn none(_: &str) -> bool {
        false
    }

    #[test]
    fn quoted_paths_drop_their_arguments() {
        assert_eq!(
            parse_image_path(r#""C:\Program Files\X\x.exe" -k"#, ROOT, &none).as_deref(),
            Some(r"C:\Program Files\X\x.exe")
        );
    }

    #[test]
    fn unquoted_paths_with_spaces_use_the_longest_existing_prefix() {
        let exists = |path: &str| path == r"C:\Program Files\X\x.exe";
        assert_eq!(
            parse_image_path(r"C:\Program Files\X\x.exe -service", ROOT, &exists).as_deref(),
            Some(r"C:\Program Files\X\x.exe")
        );
        assert_eq!(
            parse_image_path(r"C:\Program Files\X\x.exe -service", ROOT, &none).as_deref(),
            Some(r"C:\Program Files\X\x.exe")
        );
    }

    #[test]
    fn system_root_forms_expand() {
        assert_eq!(
            parse_image_path(
                r"%SystemRoot%\System32\svchost.exe -k netsvcs -p",
                ROOT,
                &none
            )
            .as_deref(),
            Some(r"C:\Windows\System32\svchost.exe")
        );
        assert_eq!(
            parse_image_path(r"\SystemRoot\System32\drivers\x.sys", ROOT, &none).as_deref(),
            Some(r"C:\Windows\System32\drivers\x.sys")
        );
        assert_eq!(
            parse_image_path(r"System32\drivers\x.sys", ROOT, &none).as_deref(),
            Some(r"C:\Windows\System32\drivers\x.sys")
        );
        assert_eq!(
            parse_image_path(r"\??\C:\Drivers\y.sys", ROOT, &none).as_deref(),
            Some(r"C:\Drivers\y.sys")
        );
    }

    fn block(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn unit_directories_expand_and_known_daemons_add_theirs() {
        let unit = unit_from_block(&block(
            "Id=docker.service\nDescription=Docker Application Container Engine\n\
             ExecStart={ path=/usr/bin/dockerd ; argv[]=/usr/bin/dockerd -H fd:// ; ignore_errors=no }\n\
             StateDirectory=\nCacheDirectory=docker-cache\nLogsDirectory=a b",
        ))
        .unwrap();
        assert_eq!(unit.name, "docker");
        assert_eq!(unit.binary.as_deref(), Some("/usr/bin/dockerd"));
        assert_eq!(
            unit.data_dirs,
            [
                "/var/cache/docker-cache",
                "/var/log/a",
                "/var/log/b",
                "/var/lib/docker"
            ]
        );
        let templated = unit_from_block(&block("Id=postgresql@16-main.service")).unwrap();
        assert_eq!(templated.data_dirs, ["/var/lib/postgresql"]);
    }

    struct Slow {
        sent: bool,
    }

    impl Read for Slow {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.sent {
                std::thread::sleep(Duration::from_secs(2));
                return Ok(0);
            }
            self.sent = true;
            let text = b"Id=a.service\nStateDirectory=a\n\nId=b.service\n";
            buf[..text.len()].copy_from_slice(text);
            Ok(text.len())
        }
    }

    #[test]
    fn a_slow_listing_returns_partial_results_with_a_flag() {
        let started = Instant::now();
        let (units, partial) = collect_units(Slow { sent: false }, Duration::from_millis(200));
        assert!(partial);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].data_dirs, ["/var/lib/a"]);
    }

    #[test]
    fn a_finished_listing_keeps_its_last_block() {
        let text = "Id=a.service\n\nId=b.service\nDescription=B";
        let (units, partial) = collect_units(std::io::Cursor::new(text), UNIT_TIMEOUT);
        assert!(!partial);
        assert_eq!(units.len(), 2);
        assert_eq!(units[1].display_name, "B");
    }
}
