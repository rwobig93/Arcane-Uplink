//! Data a network pump holds back while the persist queue has no room: the
//! identities still to upsert and the bound on held rollup rows.

use std::collections::HashMap;

use uplink_core::identity::AppIdentity;
use uplink_proto::query::UnixMs;

use super::persist_queue::PersistReport;

/// Most rollup rows a pump holds while the store is not taking writes. A busy
/// desktop produces a few hundred rows a minute (one per app, remote endpoint
/// and minute), so this keeps one to two hours of a stalled store, a few MB,
/// before the oldest are shed.
pub const MAX_HELD_ROWS: usize = 30_000;

/// Bound on held rollup data; the oldest buckets go first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldRowCap {
    max_rows: usize,
}

impl Default for HeldRowCap {
    fn default() -> Self {
        Self::new(MAX_HELD_ROWS)
    }
}

impl HeldRowCap {
    pub const fn new(max_rows: usize) -> Self {
        Self { max_rows }
    }

    pub const fn max_rows(self) -> usize {
        self.max_rows
    }

    /// Drops the entries of `held` with the oldest `bucket_start` until at
    /// most the cap remain, counts them into `report` and returns how many
    /// went. Each entry is one rollup row (or a bucket that becomes at most one).
    pub fn enforce<T>(
        self,
        held: &mut Vec<T>,
        bucket_start: impl Fn(&T) -> UnixMs,
        report: &PersistReport,
    ) -> usize {
        let excess = held.len().saturating_sub(self.max_rows);
        if excess == 0 {
            return 0;
        }
        held.sort_by_key(|entry| bucket_start(entry));
        held.drain(..excess);
        report.record_dropped_rows(excess as u64);
        excess
    }
}

/// Identities waiting for queue room, in first-seen order. A later copy of
/// an identity replaces the earlier one in place, so a stalled store holds
/// one entry per app instead of one per tick; identities are never dropped
/// because held rows reference them.
#[derive(Debug, Default)]
pub struct PendingIdentities {
    items: Vec<AppIdentity>,
    index: HashMap<String, usize>,
}

impl PendingIdentities {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn extend(&mut self, identities: impl IntoIterator<Item = AppIdentity>) {
        for identity in identities {
            match self.index.get(&identity.id) {
                Some(&at) => self.items[at] = identity,
                None => {
                    self.index.insert(identity.id.clone(), self.items.len());
                    self.items.push(identity);
                }
            }
        }
    }

    /// Takes every pending identity, leaving none.
    pub fn take(&mut self) -> Vec<AppIdentity> {
        self.index.clear();
        std::mem::take(&mut self.items)
    }

    /// Puts back identities a refused job returned, ahead of any added since
    /// they were taken.
    pub fn restore(&mut self, identities: Vec<AppIdentity>) {
        let newer = self.take();
        self.extend(identities);
        self.extend(newer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(id: &str, last_seen_secs: i64) -> AppIdentity {
        AppIdentity {
            id: id.into(),
            exe_path: format!("/bin/{id}"),
            file_hash: None,
            signer: None,
            windows_service: None,
            systemd_unit: None,
            cgroup_path: None,
            first_seen: time::OffsetDateTime::UNIX_EPOCH,
            last_seen: time::OffsetDateTime::from_unix_timestamp(last_seen_secs).unwrap(),
        }
    }

    fn ids(pending: &mut PendingIdentities) -> Vec<(String, i64)> {
        let items = pending.take();
        let out = items
            .iter()
            .map(|item| (item.id.clone(), item.last_seen.unix_timestamp()))
            .collect();
        pending.restore(items);
        out
    }

    #[test]
    fn cap_drops_the_oldest_buckets_and_counts_them() {
        let report = PersistReport::default();
        let mut held: Vec<UnixMs> = vec![300, 100, 500, 200, 400];
        let dropped = HeldRowCap::new(3).enforce(&mut held, |start| *start, &report);
        assert_eq!(dropped, 2);
        assert_eq!(held, [300, 400, 500]);
        assert_eq!(report.dropped_rows(), 2);
    }

    #[test]
    fn cap_leaves_data_within_the_bound_alone() {
        let report = PersistReport::default();
        let mut held: Vec<UnixMs> = vec![3, 1, 2];
        assert_eq!(
            HeldRowCap::new(3).enforce(&mut held, |start| *start, &report),
            0
        );
        assert_eq!(held, [3, 1, 2]);
        assert_eq!(report.dropped_rows(), 0);
    }

    #[test]
    fn pending_identities_keep_one_entry_per_app_in_first_seen_order() {
        let mut pending = PendingIdentities::default();
        pending.extend([identity("a", 1), identity("b", 1)]);
        pending.extend([identity("a", 2), identity("c", 2)]);
        assert_eq!(pending.len(), 3);
        assert_eq!(
            ids(&mut pending),
            [("a".into(), 2), ("b".into(), 1), ("c".into(), 2)]
        );
    }

    #[test]
    fn restored_identities_go_ahead_of_newer_ones() {
        let mut pending = PendingIdentities::default();
        pending.extend([identity("a", 1), identity("b", 1)]);
        let taken = pending.take();
        assert!(pending.is_empty());
        pending.extend([identity("c", 2), identity("a", 2)]);
        pending.restore(taken);
        assert_eq!(
            ids(&mut pending),
            [("a".into(), 2), ("b".into(), 1), ("c".into(), 2)]
        );
    }
}
