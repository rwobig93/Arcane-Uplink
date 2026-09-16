//! [`CounterRates`]: converts cumulative OS counters (disk bytes read,
//! interface bytes received, PDH raw counters) into per-second rates.

use std::collections::HashMap;
use std::hash::Hash;

use uplink_proto::query::UnixMs;

#[derive(Debug, Clone, Copy)]
struct Last {
    value: u64,
    ts_unix_ms: UnixMs,
}

/// Per-key previous-sample memory. The first sample for a key, a counter
/// reset/wrap (value decreased) or a non-increasing timestamp yields `None`
/// and re-baselines instead of reporting a bogus spike.
#[derive(Debug, Clone)]
pub struct CounterRates<K: Hash + Eq> {
    last: HashMap<K, Last>,
}

impl<K: Hash + Eq> Default for CounterRates<K> {
    fn default() -> Self {
        Self {
            last: HashMap::new(),
        }
    }
}

impl<K: Hash + Eq> CounterRates<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `cumulative` for `key` and returns units/second since the
    /// previous sample.
    pub fn update(&mut self, key: K, cumulative: u64, ts_unix_ms: UnixMs) -> Option<f64> {
        let current = Last {
            value: cumulative,
            ts_unix_ms,
        };
        let previous = self.last.insert(key, current)?;
        let elapsed_ms = ts_unix_ms - previous.ts_unix_ms;
        if elapsed_ms <= 0 || cumulative < previous.value {
            return None;
        }
        Some((cumulative - previous.value) as f64 * 1_000.0 / elapsed_ms as f64)
    }

    /// Drops keys that no longer exist (removed disks, closed interfaces).
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.last.retain(|key, _| keep(key));
    }

    pub fn len(&self) -> usize {
        self.last.len()
    }

    pub fn is_empty(&self) -> bool {
        self.last.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_rates_and_rebaselines_on_reset() {
        let mut rates = CounterRates::new();
        assert_eq!(rates.update("eth0", 1_000, 0), None);
        assert_eq!(rates.update("eth0", 3_000, 500), Some(4_000.0));
        assert_eq!(rates.update("eth0", 10, 1_000), None, "counter reset");
        assert_eq!(rates.update("eth0", 1_010, 2_000), Some(1_000.0));
        assert_eq!(rates.update("eth0", 2_000, 2_000), None, "no time elapsed");
    }

    #[test]
    fn keys_are_independent_and_prunable() {
        let mut rates = CounterRates::new();
        rates.update("a", 0, 0);
        rates.update("b", 0, 0);
        assert_eq!(rates.update("a", 100, 1_000), Some(100.0));
        rates.retain(|key| *key == "a");
        assert_eq!(rates.len(), 1);
        assert_eq!(rates.update("b", 100, 1_000), None);
    }
}
