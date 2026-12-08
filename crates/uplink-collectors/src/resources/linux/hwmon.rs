//! Reads temperature (and fan) sensors from `/sys/class/hwmon/hwmon*/`:
//! `tempN_input` (millidegrees C), optionally labelled by `tempN_label`,
//! chip-prefixed by the directory's `name` file.

use std::path::Path;

use uplink_proto::resources::{TemperatureKind, TemperatureReading};

/// Classifies a hwmon chip `name` by what it measures; chips this does not
/// recognise are [`TemperatureKind::Other`].
pub fn kind_from_hwmon_chip(chip: &str) -> TemperatureKind {
    let chip = chip.to_ascii_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| chip.starts_with(p));
    if starts(&["coretemp", "k10temp", "zenpower", "k8temp", "cpu_thermal"]) {
        TemperatureKind::Cpu
    } else if starts(&["nvme", "drivetemp"]) {
        TemperatureKind::Storage
    } else if starts(&["amdgpu", "nouveau", "radeon"]) {
        TemperatureKind::Gpu
    } else if starts(&["acpitz", "nct", "it87", "it86", "pch_", "w83"]) {
        TemperatureKind::Board
    } else if starts(&["bat"]) {
        TemperatureKind::Battery
    } else {
        TemperatureKind::Other
    }
}

/// Parses one hwmon directory's entries (as `(file_name, contents)` pairs -
/// real reads happen in [`read_hwmon_dir`]; this half is exercised directly
/// by unit tests against recorded fixtures, no filesystem required).
pub fn parse_hwmon_entries(
    chip_name: &str,
    entries: &[(String, String)],
) -> Vec<TemperatureReading> {
    let mut readings = Vec::new();
    for (file_name, contents) in entries {
        let Some(index) = file_name
            .strip_prefix("temp")
            .and_then(|rest| rest.strip_suffix("_input"))
        else {
            continue;
        };
        let Ok(millidegrees) = contents.trim().parse::<i64>() else {
            continue;
        };
        let label = entries
            .iter()
            .find(|(name, _)| name == &format!("temp{index}_label"))
            .map(|(_, value)| value.trim().to_string())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| format!("temp{index}"));
        readings.push(TemperatureReading {
            label: format!("{chip_name}/{label}"),
            celsius: millidegrees as f64 / 1000.0,
            kind: kind_from_hwmon_chip(chip_name),
        });
    }
    readings.sort_by(|a, b| a.label.cmp(&b.label));
    readings
}

/// Walks `/sys/class/hwmon/hwmon*/` and returns every temperature sensor
/// found. Best-effort: unreadable chips/sensors (permissions, races with
/// hot-unplug) are skipped rather than failing the whole read.
pub fn read_hwmon_dir(hwmon_root: &Path) -> Vec<TemperatureReading> {
    let mut out = Vec::new();
    let Ok(chips) = std::fs::read_dir(hwmon_root) else {
        return out;
    };
    for chip_dir in chips.flatten() {
        let path = chip_dir.path();
        let chip_name = std::fs::read_to_string(path.join("name"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| chip_dir.file_name().to_string_lossy().to_string());
        let Ok(files) = std::fs::read_dir(&path) else {
            continue;
        };
        let entries: Vec<(String, String)> = files
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with("temp") {
                    return None;
                }
                std::fs::read_to_string(entry.path())
                    .ok()
                    .map(|contents| (name, contents))
            })
            .collect();
        out.extend(parse_hwmon_entries(&chip_name, &entries));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_labelled_and_unlabelled_sensors() {
        let entries = vec![
            ("temp1_input".to_string(), "45123".to_string()),
            ("temp1_label".to_string(), "Package id 0".to_string()),
            ("temp2_input".to_string(), "39000".to_string()),
            ("curr1_input".to_string(), "1000".to_string()),
        ];
        let readings = parse_hwmon_entries("coretemp", &entries);
        assert_eq!(
            readings,
            vec![
                TemperatureReading {
                    label: "coretemp/Package id 0".into(),
                    celsius: 45.123,
                    kind: TemperatureKind::Cpu,
                },
                TemperatureReading {
                    label: "coretemp/temp2".into(),
                    celsius: 39.0,
                    kind: TemperatureKind::Cpu,
                },
            ]
        );
    }

    #[test]
    fn classifies_chips_by_what_they_measure() {
        let table = [
            ("coretemp", TemperatureKind::Cpu),
            ("k10temp", TemperatureKind::Cpu),
            ("zenpower", TemperatureKind::Cpu),
            ("nvme", TemperatureKind::Storage),
            ("drivetemp", TemperatureKind::Storage),
            ("amdgpu", TemperatureKind::Gpu),
            ("nouveau", TemperatureKind::Gpu),
            ("radeon", TemperatureKind::Gpu),
            ("acpitz", TemperatureKind::Board),
            ("nct6798", TemperatureKind::Board),
            ("it8688", TemperatureKind::Board),
            ("pch_cannonlake", TemperatureKind::Board),
            ("BAT0", TemperatureKind::Battery),
            ("iwlwifi_1", TemperatureKind::Other),
            ("mystery", TemperatureKind::Other),
            ("", TemperatureKind::Other),
        ];
        for (chip, expected) in table {
            assert_eq!(kind_from_hwmon_chip(chip), expected, "chip {chip:?}");
        }
    }

    #[test]
    fn readings_carry_the_chip_kind() {
        let entries = vec![("temp1_input".to_string(), "30000".to_string())];
        let readings = parse_hwmon_entries("nvme", &entries);
        assert_eq!(readings[0].kind, TemperatureKind::Storage);
    }

    #[test]
    fn ignores_unparseable_values() {
        let entries = vec![("temp1_input".to_string(), "not-a-number".to_string())];
        assert!(parse_hwmon_entries("chip", &entries).is_empty());
    }

    #[test]
    fn missing_hwmon_root_yields_no_readings() {
        let missing = Path::new("/does/not/exist/uplink-hwmon-test");
        assert!(read_hwmon_dir(missing).is_empty());
    }
}
