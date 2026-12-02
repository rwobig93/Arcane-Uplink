use uplink_proto::installs::TimestampPrecision;

use crate::kit::badge::Tone;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrecisionDisplay {
    pub label: &'static str,
    pub tone: Tone,
    /// The timestamp is not an exact live-observed moment.
    pub muted: bool,
}

/// Display mapping for an event's timestamp precision. The flag always comes from the event
/// payload, never from inspecting the timestamp.
pub fn precision_display(precision: TimestampPrecision) -> PrecisionDisplay {
    match precision {
        TimestampPrecision::Exact => PrecisionDisplay {
            label: "Exact",
            tone: Tone::Success,
            muted: false,
        },
        TimestampPrecision::Detected => PrecisionDisplay {
            label: "Detected",
            tone: Tone::Info,
            muted: false,
        },
        TimestampPrecision::ApproximateAtStartup => PrecisionDisplay {
            label: "Detected at startup - exact time unknown",
            tone: Tone::Warning,
            muted: true,
        },
    }
}

/// Wire name of a precision, used in exports.
pub fn precision_name(precision: TimestampPrecision) -> &'static str {
    match precision {
        TimestampPrecision::Exact => "Exact",
        TimestampPrecision::Detected => "Detected",
        TimestampPrecision::ApproximateAtStartup => "ApproximateAtStartup",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const ALL: [TimestampPrecision; 3] = [
        TimestampPrecision::Exact,
        TimestampPrecision::Detected,
        TimestampPrecision::ApproximateAtStartup,
    ];

    #[test]
    fn exact_and_detected_are_not_muted() {
        assert!(!precision_display(TimestampPrecision::Exact).muted);
        assert!(!precision_display(TimestampPrecision::Detected).muted);
    }

    #[test]
    fn approximate_is_muted_with_an_explanatory_label() {
        let display = precision_display(TimestampPrecision::ApproximateAtStartup);
        assert!(display.muted);
        let label = display.label.to_lowercase();
        assert!(label.contains("startup") && label.contains("unknown"));
    }

    #[test]
    fn labels_are_distinct() {
        let labels: HashSet<_> = ALL.iter().map(|p| precision_display(*p).label).collect();
        assert_eq!(labels.len(), 3);
    }

    #[test]
    fn names_match_the_wire_values() {
        for precision in ALL {
            let json = serde_json::to_value(precision).unwrap();
            assert_eq!(json, precision_name(precision));
        }
    }
}
