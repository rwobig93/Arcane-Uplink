//! Memory speed from the udev database entry for `/sys/class/dmi/id`.
//! `/sys/firmware/dmi/tables/DMI` is root-only, but systemd's udev
//! (`dmi_memory_id`, systemd 248+) copies the per-DIMM speeds into
//! `/run/udev/data/+dmi:id` as `E:KEY=VALUE` lines the unprivileged agent can
//! read. Older or non-systemd systems simply lack the keys.

use std::path::Path;

const DMI_ENTRY: &str = "udev/data/+dmi:id";
const DEVICE_PREFIX: &str = "MEMORY_DEVICE_";
const CONFIGURED_SUFFIX: &str = "_CONFIGURED_SPEED_MTS";
const RATED_SUFFIX: &str = "_SPEED_MTS";

/// Highest configured speed across devices, else the highest rated speed; 0
/// is unknown and ignored.
pub fn parse_udev_dmi(text: &str) -> Option<u32> {
    let mut configured = None;
    let mut rated = None;
    for line in text.lines() {
        let Some((key, value)) = line.strip_prefix("E:").and_then(|l| l.split_once('=')) else {
            continue;
        };
        let Some(rest) = key.strip_prefix(DEVICE_PREFIX) else {
            continue;
        };
        let Ok(speed) = value.trim().parse::<u32>() else {
            continue;
        };
        if speed == 0 {
            continue;
        }
        // `<n>_CONFIGURED_SPEED_MTS` also ends in `_SPEED_MTS`, so test it first.
        if rest.ends_with(CONFIGURED_SUFFIX) {
            configured = configured.max(Some(speed));
        } else if rest.ends_with(RATED_SUFFIX) {
            rated = rated.max(Some(speed));
        }
    }
    configured.or(rated)
}

/// Reads the entry under `run_root` (`/run`); `None` when absent or unreadable.
pub fn read_memory_speed_mts(run_root: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(run_root.join(DMI_ENTRY)).ok()?;
    parse_udev_dmi(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../tests/fixtures/resources/udev_dmi_id.txt");

    #[test]
    fn picks_the_highest_configured_speed_and_ignores_zero() {
        assert_eq!(parse_udev_dmi(FIXTURE), Some(3200));
    }

    #[test]
    fn falls_back_to_the_rated_speed_when_nothing_is_configured() {
        let text = "E:MEMORY_DEVICE_0_SPEED_MTS=2666\nE:MEMORY_DEVICE_0_CONFIGURED_SPEED_MTS=0\n";
        assert_eq!(parse_udev_dmi(text), Some(2666));
    }

    #[test]
    fn configured_speed_wins_over_a_higher_rated_speed() {
        let text =
            "E:MEMORY_DEVICE_0_SPEED_MTS=3200\nE:MEMORY_DEVICE_0_CONFIGURED_SPEED_MTS=2400\n";
        assert_eq!(parse_udev_dmi(text), Some(2400));
    }

    #[test]
    fn missing_keys_or_all_zero_is_none() {
        assert_eq!(parse_udev_dmi("E:ID_MODEL=x\nG:systemd\n"), None);
        assert_eq!(parse_udev_dmi("E:MEMORY_DEVICE_0_SPEED_MTS=0\n"), None);
        assert_eq!(parse_udev_dmi(""), None);
    }

    #[test]
    fn an_absent_entry_is_none() {
        assert_eq!(
            read_memory_speed_mts(Path::new("/nonexistent-run-root")),
            None
        );
    }
}
