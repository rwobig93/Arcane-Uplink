//! A reliability record normalised once so rules compare numbers and lower-case names rather than
//! raw text.

use uplink_proto::installs::{ReliabilityEvent, ReliabilityKind};

use super::tables::{bugchecks, exceptions, signals, CodeEntry};

/// Detail keys only Linux collectors write; their presence marks a record as a Linux one, so a
/// Windows record shown on a Linux client (and the reverse) still gets the right rules.
const LINUX_KEYS: [&str; 10] = [
    "Signal",
    "Unit",
    "Result",
    "Exit code",
    "Exit status",
    "Core file",
    "Kernel message",
    "Command line",
    "Boot id",
    "Limit",
];

/// Libraries that belong to Windows itself.
const SYSTEM_MODULES: [&str; 12] = [
    "ntdll.dll",
    "kernelbase.dll",
    "kernel32.dll",
    "ucrtbase.dll",
    "msvcrt.dll",
    "user32.dll",
    "gdi32.dll",
    "win32u.dll",
    "combase.dll",
    "rpcrt4.dll",
    "ole32.dll",
    "oleaut32.dll",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
}

#[derive(Debug)]
pub struct Facts<'a> {
    pub event: &'a ReliabilityEvent,
    pub os: Os,
    /// The application name without a trailing `.exe`.
    pub app: String,
    /// The faulting module's file name, lower-cased.
    pub module: Option<String>,
    pub exception: Option<u32>,
    pub bugcheck: Option<u32>,
    /// Update HRESULT, service Win32 error or installer error, by kind.
    pub error_code: Option<u32>,
    /// Linux signal number from `Signal` or a killed unit's exit status.
    pub signal: Option<u32>,
    /// Numeric service exit status (`203/EXEC` gives 203).
    pub exit_status: Option<u32>,
    /// The exception type of a .NET runtime message.
    pub dotnet_exception: Option<String>,
}

impl<'a> Facts<'a> {
    pub fn from_event(event: &'a ReliabilityEvent) -> Self {
        let detail = |key: &str| {
            event
                .details
                .get(key)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
        };
        let os = if LINUX_KEYS
            .iter()
            .any(|key| event.details.contains_key(*key))
        {
            Os::Linux
        } else {
            Os::Windows
        };
        let app = event.app_name.trim();
        let app = match app.len().checked_sub(4) {
            Some(cut) if app.is_char_boundary(cut) && app[cut..].eq_ignore_ascii_case(".exe") => {
                &app[..cut]
            }
            _ => app,
        };
        let module = detail("Faulting module").map(|m| {
            m.rsplit(['\\', '/'])
                .next()
                .unwrap_or(m)
                .to_ascii_lowercase()
        });
        let exit_text = detail("Exit status");
        let signal = detail("Signal")
            .and_then(signals::signal_by_name)
            .or_else(|| {
                if event.details.get("Exit code").map(String::as_str) == Some("killed") {
                    exit_text.and_then(signals::signal_by_name)
                } else {
                    None
                }
            })
            .map(|entry| entry.code);
        Self {
            event,
            os,
            app: app.to_owned(),
            module,
            exception: detail("Exception code").and_then(parse_hex_code),
            bugcheck: detail("Bugcheck code")
                .and_then(parse_hex_code)
                .filter(|code| *code != 0),
            error_code: error_code(event),
            signal,
            exit_status: exit_text.and_then(|v| {
                let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            }),
            dotnet_exception: dotnet_exception(event.message.as_deref()),
        }
    }

    pub fn kind(&self) -> ReliabilityKind {
        self.event.kind
    }

    pub fn detail(&self, key: &str) -> Option<&str> {
        self.event.details.get(key).map(String::as_str)
    }

    pub fn exception_entry(&self) -> Option<&'static CodeEntry> {
        self.exception.and_then(exceptions::lookup)
    }

    pub fn bugcheck_entry(&self) -> Option<&'static CodeEntry> {
        self.bugcheck.and_then(bugchecks::lookup)
    }

    pub fn is_driver_module(&self) -> bool {
        self.module.as_deref().is_some_and(|m| m.ends_with(".sys"))
    }

    pub fn is_system_module(&self) -> bool {
        self.module
            .as_deref()
            .is_some_and(|m| SYSTEM_MODULES.contains(&m))
    }

    /// A library that is neither part of Windows nor the application's own executable, which
    /// makes it a plug-in, hook or shared component the application loaded.
    pub fn is_loaded_component(&self) -> bool {
        let Some(module) = self.module.as_deref() else {
            return false;
        };
        let library = [".dll", ".ocx", ".ax"]
            .iter()
            .any(|ext| module.ends_with(ext));
        let raw = self
            .detail("Faulting module")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let in_windows = raw.contains(":\\windows\\");
        let stem = module.rsplit_once('.').map_or(module, |(stem, _)| stem);
        let own = stem == self.app.to_ascii_lowercase();
        library && !self.is_system_module() && !in_windows && !own
    }

    /// The unit name without its instance (`getty@tty1.service` gives `getty`), so no user or
    /// device specific text reaches a search.
    pub fn unit_base(&self) -> Option<String> {
        let unit = self.detail("Unit")?;
        let base = unit.split('@').next().unwrap_or(unit);
        let base = base.strip_suffix(".service").unwrap_or(base);
        (!base.is_empty()).then(|| base.to_owned())
    }

    /// The package name of a Linux `Package` detail (`crashy 1.2.3-1.fc41` gives `crashy`).
    pub fn package_name(&self) -> Option<&str> {
        self.detail("Package")?.split_whitespace().next()
    }
}

/// Parses `0xC0000005`, `c0000005`, `0x00000133 (0x0, ...)` and `D1` as hexadecimal.
pub fn parse_hex_code(text: &str) -> Option<u32> {
    let token = text
        .trim()
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()?;
    let digits = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .unwrap_or(token);
    if digits.is_empty() || digits.len() > 8 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

/// A `0x`-prefixed value is hexadecimal, an eight digit value with hex letters is hexadecimal and
/// everything else is decimal.
fn parse_error_number(text: &str) -> Option<u32> {
    let token = text
        .trim()
        .trim_start_matches("%%")
        .split_whitespace()
        .next()?;
    if token.starts_with("0x") || token.starts_with("0X") {
        return parse_hex_code(token);
    }
    if token.len() == 8 && token.chars().all(|c| c.is_ascii_hexdigit()) {
        return parse_hex_code(token);
    }
    token.parse().ok()
}

fn error_code(event: &ReliabilityEvent) -> Option<u32> {
    let detail = |key: &str| event.details.get(key).map(String::as_str);
    match event.kind {
        ReliabilityKind::UpdateFailure => detail("Error code").and_then(parse_error_number),
        ReliabilityKind::ServiceFailure => detail("Error code")
            .and_then(parse_error_number)
            .map(win32_from_hresult),
        ReliabilityKind::InstallFailure => detail("Error code")
            .or(detail("Error"))
            .and_then(parse_error_number)
            .or_else(|| number_after_error(event.message.as_deref()?))
            .or_else(|| number_after_error(detail("Error")?)),
        _ => None,
    }
}

/// `0x80070005` wraps Win32 error 5; other values stay as they are.
fn win32_from_hresult(code: u32) -> u32 {
    if code >> 16 == 0x8007 {
        code & 0xFFFF
    } else {
        code
    }
}

/// The number in `Error 1603` or `error code: 1603`.
fn number_after_error(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find("error")? + "error".len();
    let rest = lower[at..].trim_start_matches(|c: char| c.is_whitespace() || c == ':');
    let rest = rest.strip_prefix("code").unwrap_or(rest);
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ':');
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn dotnet_exception(message: Option<&str>) -> Option<String> {
    let message = message?;
    let at = message.find("Exception Info:")? + "Exception Info:".len();
    let kind: String = message[at..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '`'))
        .collect();
    (!kind.is_empty()).then_some(kind)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::features::installs::lib::fixtures::reliability;

    fn with(kind: ReliabilityKind, details: &[(&str, &str)]) -> ReliabilityEvent {
        let mut event = reliability(0);
        event.kind = kind;
        event.details = details
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>();
        event
    }

    #[test]
    fn code_formats_resolve_to_the_same_value() {
        for text in ["0xC0000005", "c0000005", "0xc0000005", " C0000005 "] {
            assert_eq!(parse_hex_code(text), Some(0xC000_0005), "{text}");
        }
        assert_eq!(
            parse_hex_code("0x00000133 (0x0000000000000000, 0x1, 0x2, 0x3)"),
            Some(0x133)
        );
        assert_eq!(parse_hex_code("0xD1"), Some(0xD1));
        assert_eq!(parse_hex_code("133"), Some(0x133));
        assert_eq!(parse_hex_code("not a code"), None);
        assert_eq!(parse_hex_code("0x123456789"), None);
        assert_eq!(parse_hex_code(""), None);
    }

    #[test]
    fn bugcheck_formats_find_the_same_entry() {
        for text in ["0x00000133 (0x0, 0x1)", "0x133", "133"] {
            let event = with(ReliabilityKind::SystemCrash, &[("Bugcheck code", text)]);
            assert_eq!(Facts::from_event(&event).bugcheck, Some(0x133), "{text}");
        }
        let zero = with(ReliabilityKind::SystemCrash, &[("Bugcheck code", "0x0")]);
        assert_eq!(Facts::from_event(&zero).bugcheck, None);
    }

    #[test]
    fn module_and_app_names_are_normalised() {
        let mut event = with(
            ReliabilityKind::Crash,
            &[("Faulting module", "C:\\Windows\\System32\\NTDLL.dll")],
        );
        event.app_name = "Widget.EXE".into();
        let facts = Facts::from_event(&event);
        assert_eq!(facts.app, "Widget");
        assert_eq!(facts.module.as_deref(), Some("ntdll.dll"));
        assert!(facts.is_system_module());
        assert!(!facts.is_loaded_component());
    }

    #[test]
    fn components_drivers_and_the_app_itself_are_told_apart() {
        let plugin = with(
            ReliabilityKind::Crash,
            &[("Faulting module", "overlay64.dll")],
        );
        assert!(Facts::from_event(&plugin).is_loaded_component());
        let driver = with(
            ReliabilityKind::Crash,
            &[("Faulting module", "nvlddmkm.sys")],
        );
        let facts = Facts::from_event(&driver);
        assert!(facts.is_driver_module() && !facts.is_loaded_component());
        let own = with(ReliabilityKind::Crash, &[("Faulting module", "widget.dll")]);
        let mut own_event = own;
        own_event.app_name = "widget.exe".into();
        assert!(!Facts::from_event(&own_event).is_loaded_component());
    }

    #[test]
    fn the_os_follows_the_detail_keys() {
        let windows = with(ReliabilityKind::Crash, &[("Exception code", "0xc0000005")]);
        assert_eq!(Facts::from_event(&windows).os, Os::Windows);
        let linux = with(ReliabilityKind::Crash, &[("Signal", "SIGSEGV")]);
        let facts = Facts::from_event(&linux);
        assert_eq!(facts.os, Os::Linux);
        assert_eq!(facts.signal, Some(11));
    }

    #[test]
    fn service_error_codes_unwrap_win32_hresults() {
        for text in ["1053", "%%1053", "0x8007041d"] {
            let event = with(ReliabilityKind::ServiceFailure, &[("Error code", text)]);
            assert_eq!(Facts::from_event(&event).error_code, Some(1053), "{text}");
        }
    }

    #[test]
    fn update_and_installer_codes_parse() {
        let update = with(
            ReliabilityKind::UpdateFailure,
            &[("Error code", "0x80073d02")],
        );
        assert_eq!(Facts::from_event(&update).error_code, Some(0x8007_3D02));
        let mut msi = with(
            ReliabilityKind::InstallFailure,
            &[("Error", "Installation failed.")],
        );
        msi.message =
            Some("Product: Widget -- Error 1603. Fatal error during installation.".into());
        assert_eq!(Facts::from_event(&msi).error_code, Some(1603));
    }

    #[test]
    fn linux_exit_statuses_and_killed_signals_parse() {
        let exit = with(
            ReliabilityKind::ServiceFailure,
            &[
                ("Unit", "backup.service"),
                ("Exit code", "exited"),
                ("Exit status", "203/EXEC"),
            ],
        );
        let facts = Facts::from_event(&exit);
        assert_eq!(facts.exit_status, Some(203));
        assert_eq!(facts.signal, None);
        let killed = with(
            ReliabilityKind::ServiceFailure,
            &[
                ("Unit", "backup.service"),
                ("Exit code", "killed"),
                ("Exit status", "SEGV"),
            ],
        );
        assert_eq!(Facts::from_event(&killed).signal, Some(11));
    }

    #[test]
    fn the_dotnet_exception_type_is_extracted() {
        let mut event = reliability(0);
        event.message = Some(
            "Application: w.exe\nException Info: System.NullReferenceException\nStack:".into(),
        );
        assert_eq!(
            Facts::from_event(&event).dotnet_exception.as_deref(),
            Some("System.NullReferenceException")
        );
    }

    #[test]
    fn unit_names_lose_their_instance() {
        let event = with(ReliabilityKind::Crash, &[("Unit", "user@1000.service")]);
        assert_eq!(
            Facts::from_event(&event).unit_base().as_deref(),
            Some("user")
        );
        let plain = with(ReliabilityKind::Crash, &[("Unit", "backup.service")]);
        assert_eq!(
            Facts::from_event(&plain).unit_base().as_deref(),
            Some("backup")
        );
    }
}
