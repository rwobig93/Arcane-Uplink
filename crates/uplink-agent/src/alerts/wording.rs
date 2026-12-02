//! Plain-language text shared by alert summaries and notification channels.
//!
//! Summaries and notification titles are stored and sent to users, so every
//! number carries a unit and every duration is spoken ("5 minutes").

use uplink_proto::alerts::Severity;
use uplink_proto::installs::PackageSourceKind;

pub struct Wording;

impl Wording {
    /// "5 minutes", "1 hour 2 minutes", "30 seconds".
    pub fn duration(ms: u64) -> String {
        let total_secs = ms / 1_000;
        if total_secs == 0 {
            return "less than a second".to_string();
        }
        let (hours, minutes, seconds) =
            (total_secs / 3_600, total_secs % 3_600 / 60, total_secs % 60);
        let mut parts = Vec::new();
        if hours > 0 {
            parts.push(Self::plural(hours, "hour"));
        }
        if minutes > 0 {
            parts.push(Self::plural(minutes, "minute"));
        }
        if seconds > 0 && hours == 0 {
            parts.push(Self::plural(seconds, "second"));
        }
        parts.join(" ")
    }

    /// Formats `value` with the unit implied by the series name suffix,
    /// rounded to three significant digits.
    pub fn value(series: &str, value: f64) -> String {
        if series.ends_with("_pct") {
            format!("{}%", Self::round(value))
        } else if series.ends_with("_bps") {
            Self::rate(value)
        } else if series.ends_with("_bytes") {
            Self::size(value)
        } else if series.ends_with("_c") {
            format!("{} \u{b0}C", Self::round(value))
        } else {
            Self::round(value)
        }
    }

    /// Bytes per second as "1.5 MB/s".
    pub fn rate(bytes_per_sec: f64) -> String {
        format!("{}/s", Self::size(bytes_per_sec))
    }

    /// Bytes as "420 KB".
    pub fn size(bytes: f64) -> String {
        const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
        let mut scaled = bytes;
        let mut unit = 0;
        while scaled.abs() >= 1_000.0 && unit < UNITS.len() - 1 {
            scaled /= 1_000.0;
            unit += 1;
        }
        format!("{} {}", Self::round(scaled), UNITS[unit])
    }

    /// Display name of an install source ("Windows Registry", "dpkg/apt").
    pub fn install_source(source: &PackageSourceKind) -> String {
        match source {
            PackageSourceKind::WindowsRegistry => "Windows Registry",
            PackageSourceKind::Msi => "MSI",
            PackageSourceKind::Msix => "MSIX",
            PackageSourceKind::Winget => "winget",
            PackageSourceKind::Chocolatey => "Chocolatey",
            PackageSourceKind::Scoop => "Scoop",
            PackageSourceKind::Dpkg => "dpkg/apt",
            PackageSourceKind::Dnf => "dnf",
            PackageSourceKind::Pacman => "pacman",
            PackageSourceKind::Zypper => "zypper",
            PackageSourceKind::Snap => "Snap",
            PackageSourceKind::Flatpak => "Flatpak",
            PackageSourceKind::PackageKit => "PackageKit",
            PackageSourceKind::AppImage => "AppImage",
            PackageSourceKind::RpmOstree => "rpm-ostree",
            PackageSourceKind::Other(label) => label,
        }
        .to_string()
    }

    pub fn severity(severity: Severity) -> &'static str {
        match severity {
            Severity::Info => "Info",
            Severity::Warning => "Warning",
            Severity::Critical => "Critical",
        }
    }

    /// The one notification title every channel uses:
    /// "[Warning] CPU high - alert" or "[Warning] CPU high - cleared".
    pub fn notification_title(severity: Severity, rule_name: &str, resolved: bool) -> String {
        format!(
            "[{}] {rule_name} - {}",
            Self::severity(severity),
            if resolved { "cleared" } else { "alert" }
        )
    }

    fn plural(count: u64, unit: &str) -> String {
        if count == 1 {
            format!("1 {unit}")
        } else {
            format!("{count} {unit}s")
        }
    }

    fn round(value: f64) -> String {
        if !value.is_finite() {
            return value.to_string();
        }
        if value == 0.0 {
            return "0".to_string();
        }
        let magnitude = value.abs().log10().floor() as i32 + 1;
        let decimals = (3 - magnitude).max(0) as usize;
        let text = format!("{value:.decimals$}");
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_spoken() {
        assert_eq!(Wording::duration(300_000), "5 minutes");
        assert_eq!(Wording::duration(60_000), "1 minute");
        assert_eq!(Wording::duration(3_720_000), "1 hour 2 minutes");
        assert_eq!(Wording::duration(30_000), "30 seconds");
        assert_eq!(Wording::duration(90_000), "1 minute 30 seconds");
        assert_eq!(Wording::duration(200), "less than a second");
    }

    #[test]
    fn values_take_their_unit_from_the_series_suffix() {
        assert_eq!(Wording::value("resources.cpu.total_pct", 93.4123), "93.4%");
        assert_eq!(Wording::value("resources.cpu.temp_c", 71.0), "71 \u{b0}C");
        assert_eq!(Wording::value("net.down_bps", 1_500_000.0), "1.5 MB/s");
        assert_eq!(
            Wording::value("resources.memory.used_bytes", 420_000.0),
            "420 KB"
        );
        assert_eq!(Wording::value("other.count", 12.3456), "12.3");
    }

    #[test]
    fn rounding_keeps_three_significant_digits() {
        assert_eq!(Wording::round(0.012345), "0.0123");
        assert_eq!(Wording::round(1234.5), "1234");
        assert_eq!(Wording::round(100.0), "100");
        assert_eq!(Wording::round(0.0), "0");
    }

    #[test]
    fn rates_are_humanised() {
        assert_eq!(Wording::rate(512.0), "512 B/s");
        assert_eq!(Wording::rate(2_500_000.0), "2.5 MB/s");
    }

    #[test]
    fn notification_titles_share_one_shape() {
        assert_eq!(
            Wording::notification_title(Severity::Warning, "CPU high", false),
            "[Warning] CPU high - alert"
        );
        assert_eq!(
            Wording::notification_title(Severity::Critical, "CPU high", true),
            "[Critical] CPU high - cleared"
        );
    }

    #[test]
    fn install_sources_are_not_debug_names() {
        assert_eq!(
            Wording::install_source(&PackageSourceKind::WindowsRegistry),
            "Windows Registry"
        );
        assert_eq!(
            Wording::install_source(&PackageSourceKind::Other("custom".into())),
            "custom"
        );
    }
}
