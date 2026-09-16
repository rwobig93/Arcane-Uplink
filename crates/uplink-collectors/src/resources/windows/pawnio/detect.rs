//! PawnIO presence detection and module location. Detection only reads the
//! installer's uninstall registry entry (the marker LibreHardwareMonitor also
//! uses); nothing is ever downloaded or installed.

use std::path::PathBuf;

/// Official PawnIO installer releases - surfaced to the UI as an opt-in link.
pub const PAWNIO_INSTALLER_URL: &str = "https://github.com/namazso/PawnIO.Setup/releases";
/// Official signed module releases (`IntelMSR.bin`, `AMDFamily17.bin`).
pub const PAWNIO_MODULES_URL: &str = "https://github.com/namazso/PawnIO.Modules/releases";

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO";

/// Installed PawnIO version from `HKLM\...\Uninstall\PawnIO\DisplayVersion`,
/// `None` when PawnIO is not installed.
pub fn installed_version() -> Option<String> {
    let key = windows_registry::LOCAL_MACHINE.open(UNINSTALL_KEY).ok()?;
    normalise_version(&key.get_string("DisplayVersion").ok()?)
}

fn normalise_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Directory the user places upstream PawnIO module `.bin` files in:
/// `%ProgramData%\ArcaneUplink\pawnio-modules`.
pub fn default_modules_dir() -> PathBuf {
    let program_data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    PathBuf::from(program_data)
        .join("ArcaneUplink")
        .join("pawnio-modules")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_normalisation_drops_blank_values() {
        assert_eq!(normalise_version(" 2.2.0\0"), Some("2.2.0".into()));
        assert_eq!(normalise_version("  "), None);
    }

    #[test]
    fn modules_dir_is_under_arcane_uplink_program_data() {
        let dir = default_modules_dir();
        assert!(dir.ends_with(r"ArcaneUplink\pawnio-modules"));
    }
}
