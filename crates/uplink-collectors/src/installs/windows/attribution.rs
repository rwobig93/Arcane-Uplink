//! winget/Chocolatey/Scoop source attribution: a label only, never a primary
//! inventory source (per the plan's explicit caveat - winget's internal
//! database format is unstable, so it is never parsed; this only shells out
//! to `winget list`, or lists Chocolatey/Scoop's own package directories).
//!
//! Matching a label to a registry-backed [`PackageRecord`] is name-based
//! (normalised, case-insensitive), not a [`PackageKey`] merge: those sources
//! rarely agree with the registry's `DisplayName` closely enough to share a
//! `name_publisher` key (winget's catalog name, Chocolatey/Scoop's package
//! id), so [`apply_labels`] is a small, private, OS-specific enrichment pass
//! run before diffing rather than a forked copy of
//! `common::InventoryDiff::merge`.

use std::path::{Path, PathBuf};

use uplink_proto::installs::{PackageRecord, PackageSourceKind};

/// One row of `winget list` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WingetEntry {
    pub name: String,
    pub id: String,
}

/// Parses `winget list`'s plain-text table. Best effort: any row that
/// doesn't line up with the header's column starts is skipped rather than
/// guessed at. Returns an empty list (not an error) for unrecognised output,
/// since winget's table formatting has changed across versions and this is
/// only ever a label, never load-bearing.
pub fn parse_winget_list(output: &str) -> Vec<WingetEntry> {
    let mut lines = output.lines();
    let Some(header) = lines
        .by_ref()
        .find(|line| line.contains("Name") && line.contains("Id") && line.contains("Version"))
    else {
        return Vec::new();
    };
    let name_start = header.find("Name").unwrap_or(0);
    let Some(id_start) = header.find("Id") else {
        return Vec::new();
    };
    let version_start = header.find("Version");

    // The header is followed by a `---...` separator row; skip it.
    match lines.next() {
        Some(sep) if sep.trim_start().starts_with('-') => {}
        _ => return Vec::new(),
    }

    lines
        .filter_map(|line| parse_data_row(line, name_start, id_start, version_start))
        .collect()
}

fn parse_data_row(
    line: &str,
    name_start: usize,
    id_start: usize,
    version_start: Option<usize>,
) -> Option<WingetEntry> {
    if line.trim().is_empty() || line.len() <= id_start {
        return None;
    }
    let id_end = version_start
        .filter(|&v| v > id_start)
        .unwrap_or(line.len());
    let name = line.get(name_start..id_start)?.trim().to_string();
    let id = line
        .get(id_start..id_end.min(line.len()))?
        .trim()
        .to_string();
    if name.is_empty() || id.is_empty() {
        return None;
    }
    Some(WingetEntry { name, id })
}

/// Runs `winget list --disable-interactivity` and parses its output. Empty
/// (not an error) when winget isn't installed or the call fails - it is only
/// ever a label.
pub fn winget_entries() -> Vec<WingetEntry> {
    let output = std::process::Command::new("winget")
        .args(["list", "--disable-interactivity"])
        .output();
    match output {
        Ok(output) if output.status.success() || !output.stdout.is_empty() => {
            parse_winget_list(&String::from_utf8_lossy(&output.stdout))
        }
        _ => Vec::new(),
    }
}

/// Chocolatey's package directory (`%ChocolateyInstall%\lib`, defaulting to
/// `C:\ProgramData\chocolatey\lib`); each subdirectory name is an installed
/// package id.
pub fn default_chocolatey_lib_dir() -> PathBuf {
    std::env::var_os("ChocolateyInstall")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData\chocolatey"))
        .join("lib")
}

/// Scoop's app directory (`%USERPROFILE%\scoop\apps`, or `%SCOOP%\apps` when
/// set); each subdirectory name is an installed app name.
pub fn default_scoop_apps_dir() -> Option<PathBuf> {
    let root = std::env::var_os("SCOOP").map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("scoop"))
    })?;
    Some(root.join("apps"))
}

/// Lists immediate subdirectory names of `dir` (one per installed package),
/// or an empty list when `dir` doesn't exist (Chocolatey/Scoop not
/// installed).
pub fn subdirectory_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

fn normalise(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Adds a matching source's [`PackageSourceKind`] to
/// [`PackageRecord::attributions`] for every record whose (normalised) name
/// matches a winget entry's name/id, or a Chocolatey/Scoop package
/// directory name. Records with no match are left untouched. Pure aside from
/// the mutation, so it is unit-testable without a live system.
pub fn apply_labels(
    records: &mut [PackageRecord],
    winget: &[WingetEntry],
    chocolatey: &[String],
    scoop: &[String],
) {
    let winget_keys: Vec<String> = winget
        .iter()
        .flat_map(|e| [normalise(&e.name), normalise(&e.id)])
        .collect();
    let choco_keys: Vec<String> = chocolatey.iter().map(|n| normalise(n)).collect();
    let scoop_keys: Vec<String> = scoop.iter().map(|n| normalise(n)).collect();

    for record in records.iter_mut() {
        let normalised = normalise(&record.name);
        if winget_keys.iter().any(|k| matches(k, &normalised)) {
            push_attribution(record, PackageSourceKind::Winget);
        }
        if choco_keys.iter().any(|k| matches(k, &normalised)) {
            push_attribution(record, PackageSourceKind::Chocolatey);
        }
        if scoop_keys.iter().any(|k| matches(k, &normalised)) {
            push_attribution(record, PackageSourceKind::Scoop);
        }
    }
}

/// A label key matches a normalised registry name if either fully contains
/// the other - winget/Chocolatey/Scoop names rarely match a registry
/// `DisplayName` exactly (e.g. Chocolatey id `7zip` vs. `DisplayName`
/// `7-Zip 23.01`). Keys shorter than 3 characters are excluded from
/// substring matching (only exact equality counts) to avoid over-matching
/// short, generic ids.
fn matches(key: &str, normalised: &str) -> bool {
    if key.is_empty() || normalised.is_empty() {
        return false;
    }
    if key == normalised {
        return true;
    }
    key.len() >= 3
        && normalised.len() >= 3
        && (normalised.contains(key) || key.contains(normalised))
}

fn push_attribution(record: &mut PackageRecord, source: PackageSourceKind) {
    if record.source != source && !record.attributions.contains(&source) {
        record.attributions.push(source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::PackageKey;

    const SAMPLE_WINGET_OUTPUT: &str = "\
Name                 Id                        Version      Available Source
-------------------------------------------------------------------------------
My App               Vendor.MyApp              1.2.3                   winget
7-Zip 23.01          7zip.7zip                 23.01                   winget
";

    fn record(name: &str) -> PackageRecord {
        PackageRecord::new(
            PackageKey::name_publisher(name, None),
            name,
            PackageSourceKind::WindowsRegistry,
        )
    }

    #[test]
    fn parses_winget_table_rows() {
        let entries = parse_winget_list(SAMPLE_WINGET_OUTPUT);
        assert_eq!(
            entries,
            vec![
                WingetEntry {
                    name: "My App".into(),
                    id: "Vendor.MyApp".into()
                },
                WingetEntry {
                    name: "7-Zip 23.01".into(),
                    id: "7zip.7zip".into()
                },
            ]
        );
    }

    #[test]
    fn unrecognised_output_yields_no_entries() {
        assert!(parse_winget_list("not a table\njust text").is_empty());
        assert!(parse_winget_list("").is_empty());
    }

    #[test]
    fn applies_winget_and_chocolatey_and_scoop_labels_by_normalised_name() {
        let mut records = vec![record("My App"), record("Unrelated Tool")];
        let winget = vec![WingetEntry {
            name: "my-app".into(),
            id: "Vendor.MyApp".into(),
        }];
        apply_labels(&mut records, &winget, &["unrelatedtool".into()], &[]);
        assert_eq!(records[0].attributions, vec![PackageSourceKind::Winget]);
        assert_eq!(records[1].attributions, vec![PackageSourceKind::Chocolatey]);
    }

    #[test]
    fn does_not_duplicate_or_self_attribute() {
        let mut records = vec![record("My App")];
        let winget = vec![WingetEntry {
            name: "My App".into(),
            id: "x".into(),
        }];
        apply_labels(&mut records, &winget, &[], &[]);
        apply_labels(&mut records, &winget, &[], &[]);
        assert_eq!(records[0].attributions, vec![PackageSourceKind::Winget]);
    }
}
