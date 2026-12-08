//! Shared value formatting.

pub mod export;
pub mod quiet_hours;
pub mod rate;
pub mod text;
pub mod time;
pub mod time_of_day;
pub mod units;

pub use export::{ExportCell, ExportFormat, ExportTable};
pub use rate::{scale_network_rate_series, NetworkRateFormatter, ScaledSeries};
pub use text::truncate_chars;
pub use units::{format_size, format_size_approximate, ScaledMetricUnit};

/// Shown wherever a value is not known; never a fabricated zero.
pub const UNKNOWN: &str = "unknown";
