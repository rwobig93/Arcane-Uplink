//! Shared agent-local daily windows, used by alerts (quiet hours) and updates
//! (auto update allowed hours). Promoted out of `alerts` in item 12-2;
//! `alerts` re-exports [`QuietHours`], so its IPC shape is unchanged.

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;

// The doc comment and `export_to = "alerts/"` are kept exactly as they were
// before the move, so the generated `alerts/QuietHours.ts` stays byte-identical.
/// Notification suppression window in agent-local time. `start == end`
/// disables the window; `start > end` wraps past midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "alerts/"))]
#[serde(default)]
pub struct QuietHours {
    pub enabled: bool,
    pub start_minute_of_day: u16,
    pub end_minute_of_day: u16,
}

/// Minutes in a day; valid minute-of-day values are `0..MINUTES_PER_DAY`.
pub const MINUTES_PER_DAY: u16 = 24 * 60;

impl QuietHours {
    /// Whether `minute_of_day` (0..1440) falls inside the window.
    pub fn contains(&self, minute_of_day: u16) -> bool {
        let (start, end) = (self.start_minute_of_day, self.end_minute_of_day);
        if !self.enabled || start == end {
            false
        } else if start < end {
            minute_of_day >= start && minute_of_day < end
        } else {
            minute_of_day >= start || minute_of_day < end
        }
    }

    /// Whether both bounds are valid minutes of the day.
    pub fn is_valid(&self) -> bool {
        self.start_minute_of_day < MINUTES_PER_DAY && self.end_minute_of_day < MINUTES_PER_DAY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::FrameCodec;

    #[test]
    fn the_alerts_path_is_the_same_type() {
        let shared = QuietHours {
            enabled: true,
            start_minute_of_day: 60,
            end_minute_of_day: 120,
        };
        let via_alerts: crate::alerts::QuietHours = shared;
        assert_eq!(via_alerts, shared);
    }

    #[test]
    fn the_wire_shape_is_unchanged_by_the_move() {
        #[derive(Serialize)]
        struct PreMoveQuietHours {
            enabled: bool,
            start_minute_of_day: u16,
            end_minute_of_day: u16,
        }
        let encoded = FrameCodec::encode(&PreMoveQuietHours {
            enabled: true,
            start_minute_of_day: 1320,
            end_minute_of_day: 420,
        })
        .unwrap();
        let decoded: QuietHours = FrameCodec::decode(&encoded).unwrap();
        assert_eq!(
            decoded,
            QuietHours {
                enabled: true,
                start_minute_of_day: 1320,
                end_minute_of_day: 420,
            }
        );
    }

    #[test]
    fn validity_rejects_minutes_past_the_end_of_the_day() {
        let mut window = QuietHours {
            enabled: true,
            start_minute_of_day: 0,
            end_minute_of_day: MINUTES_PER_DAY - 1,
        };
        assert!(window.is_valid());
        window.end_minute_of_day = MINUTES_PER_DAY;
        assert!(!window.is_valid());
    }
}
