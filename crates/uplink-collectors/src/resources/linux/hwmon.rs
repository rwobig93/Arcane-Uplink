//! Reads temperature (and fan) sensors from `/sys/class/hwmon/hwmon*/`:
//! `tempN_input` (millidegrees C), optionally labelled by `tempN_label`,
//! chip-prefixed by the directory's `name` file.

use std::path::Path;

use uplink_proto::resources::TemperatureReading;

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
                },
                TemperatureReading {
                    label: "coretemp/temp2".into(),
                    celsius: 39.0,
                },
            ]
        );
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
