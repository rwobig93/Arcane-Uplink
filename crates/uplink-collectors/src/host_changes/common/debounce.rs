//! Holds changes for a window. [`KeyedDebouncer`] is the generic window;
//! [`Debouncer`] suppresses devices that flap: a plug and unplug (or the
//! reverse) inside the window cancels out and reports nothing.

use std::collections::BTreeMap;
use std::time::Duration;

use uplink_proto::host_changes::{DeviceInfo, HostChange};
use uplink_proto::query::UnixMs;

use super::diff::InventoryDiff;

pub const DEFAULT_DEBOUNCE: Duration = Duration::from_secs(5);

/// Holds one value per key for `window` from the key's first arrival. Time
/// is passed in, never read, so behaviour is deterministic.
#[derive(Debug)]
pub struct KeyedDebouncer<V> {
    window_ms: UnixMs,
    pending: BTreeMap<String, Slot<V>>,
}

#[derive(Debug)]
struct Slot<V> {
    first_ms: UnixMs,
    value: V,
}

impl<V> KeyedDebouncer<V> {
    pub fn new(window: Duration) -> Self {
        Self {
            window_ms: UnixMs::try_from(window.as_millis()).unwrap_or(UnixMs::MAX),
            pending: BTreeMap::new(),
        }
    }

    /// Replaces what is held for `key` with `merge(held)`. A key with
    /// nothing held starts its window at `now_ms`; a held one keeps its
    /// window start. Returning `None` drops the key.
    pub fn update(
        &mut self,
        key: String,
        now_ms: UnixMs,
        merge: impl FnOnce(Option<V>) -> Option<V>,
    ) {
        let (first_ms, held) = match self.pending.remove(&key) {
            Some(slot) => (slot.first_ms, Some(slot.value)),
            None => (now_ms, None),
        };
        if let Some(value) = merge(held) {
            self.pending.insert(key, Slot { first_ms, value });
        }
    }

    /// The values whose window has passed with the start of that window,
    /// oldest first. A start further ahead than the window comes from a clock
    /// that has since gone back and counts as passed.
    pub fn drain_ready(&mut self, now_ms: UnixMs) -> Vec<(UnixMs, V)> {
        let ready: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, slot)| now_ms.abs_diff(slot.first_ms) >= self.window_ms.unsigned_abs())
            .map(|(key, _)| key.clone())
            .collect();
        let mut held: Vec<Slot<V>> = ready
            .into_iter()
            .filter_map(|key| self.pending.remove(&key))
            .collect();
        held.sort_by_key(|slot| slot.first_ms);
        held.into_iter()
            .map(|slot| (slot.first_ms, slot.value))
            .collect()
    }

    /// Milliseconds until the next held value is ready, `None` if nothing
    /// is held.
    pub fn next_ready_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.pending
            .values()
            .map(|slot| (slot.first_ms + self.window_ms - now_ms).clamp(0, self.window_ms))
            .min()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// The device-side view of a pending change: what the device was before the
/// first change in the window and what it is after the latest.
#[derive(Debug, Clone)]
struct Pending {
    before: Option<DeviceInfo>,
    after: Option<DeviceInfo>,
    ts_unix_ms: UnixMs,
}

impl Pending {
    /// `None` when the window's changes cancel out.
    fn change(&self) -> Option<HostChange> {
        match (&self.before, &self.after) {
            (None, None) => None,
            (Some(before), Some(after)) if before == after => None,
            (None, Some(after)) => Some(InventoryDiff::added(after.clone(), self.ts_unix_ms)),
            (Some(before), None) => Some(InventoryDiff::removed(before.clone(), self.ts_unix_ms)),
            // A plug-in device that was both present and replaced inside the
            // window has no change worth reporting.
            (Some(before), Some(after)) => {
                after.class.hardware().map(|_| HostChange::HardwareChanged {
                    class: after.class,
                    before: Some(before.clone()),
                    after: Some(after.clone()),
                    ts_unix_ms: self.ts_unix_ms,
                })
            }
        }
    }
}

/// Holds device changes for `window` so flapping devices cancel out.
#[derive(Debug)]
pub struct Debouncer {
    held: KeyedDebouncer<Pending>,
}

impl Debouncer {
    pub fn new(window: Duration) -> Self {
        Self {
            held: KeyedDebouncer::new(window),
        }
    }

    /// Takes a change. Device and hardware changes are held and `None` is
    /// returned; anything else (file changes) is returned at once.
    pub fn push(&mut self, change: HostChange, now_ms: UnixMs) -> Option<HostChange> {
        let (before, after, ts_unix_ms) = match change {
            HostChange::DeviceAdded { device, ts_unix_ms } => (None, Some(device), ts_unix_ms),
            HostChange::DeviceRemoved { device, ts_unix_ms } => (Some(device), None, ts_unix_ms),
            HostChange::HardwareChanged {
                before,
                after,
                ts_unix_ms,
                ..
            } => (before, after, ts_unix_ms),
            other @ HostChange::FileChanged { .. } => return Some(other),
        };
        let id = after.as_ref().or(before.as_ref())?.id.clone();
        self.held.update(id, now_ms, |held| match held {
            None => Some(Pending {
                before,
                after,
                ts_unix_ms,
            }),
            Some(held) => {
                let merged = Pending {
                    before: held.before,
                    after,
                    ts_unix_ms,
                };
                merged.change().is_some().then_some(merged)
            }
        });
        None
    }

    /// The held changes that have waited out the window, oldest first.
    pub fn drain_ready(&mut self, now_ms: UnixMs) -> Vec<HostChange> {
        self.held
            .drain_ready(now_ms)
            .into_iter()
            .filter_map(|(_, held)| held.change())
            .collect()
    }

    /// Milliseconds until the next held change is ready, `None` if nothing
    /// is held.
    pub fn next_ready_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.held.next_ready_in(now_ms)
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::host_changes::{DeviceClass, FileChangeKind};

    use super::*;

    fn device(id: &str, class: DeviceClass, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            class,
            name: name.into(),
            details: None,
        }
    }

    fn usb(id: &str) -> DeviceInfo {
        device(id, DeviceClass::Usb, "Mouse")
    }

    fn debouncer() -> Debouncer {
        Debouncer::new(DEFAULT_DEBOUNCE)
    }

    #[test]
    fn a_keyed_window_starts_at_the_first_arrival_and_is_not_extended() {
        let mut keyed = KeyedDebouncer::<u32>::new(Duration::from_secs(10));
        keyed.update("a".into(), 1_000, |_| Some(1));
        keyed.update("a".into(), 9_000, |held| held.map(|value| value + 1));
        keyed.update("b".into(), 5_000, |_| Some(7));
        assert_eq!(keyed.next_ready_in(2_000), Some(9_000));
        assert!(keyed.drain_ready(10_999).is_empty());
        assert_eq!(keyed.drain_ready(11_000), vec![(1_000, 2)]);
        assert_eq!(keyed.next_ready_in(11_000), Some(4_000));
        assert_eq!(keyed.drain_ready(15_000), vec![(5_000, 7)]);
        assert!(keyed.is_empty());
        assert_eq!(keyed.next_ready_in(15_000), None);
    }

    #[test]
    fn a_value_held_before_the_clock_went_back_is_still_released() {
        let mut keyed = KeyedDebouncer::<u32>::new(Duration::from_secs(10));
        keyed.update("a".into(), 1_000_000_000, |_| Some(1));
        assert_eq!(keyed.next_ready_in(1_000), Some(10_000));
        assert_eq!(keyed.drain_ready(11_000), vec![(1_000_000_000, 1)]);
    }

    #[test]
    fn a_keyed_merge_returning_nothing_drops_the_key() {
        let mut keyed = KeyedDebouncer::<u32>::new(Duration::from_secs(10));
        keyed.update("a".into(), 0, |_| Some(1));
        keyed.update("a".into(), 1, |_| None);
        assert!(keyed.is_empty());
        keyed.update("a".into(), 20_000, |held| {
            assert!(held.is_none(), "a dropped key starts afresh");
            Some(2)
        });
        assert_eq!(keyed.drain_ready(30_000), vec![(20_000, 2)]);
    }

    #[test]
    fn a_change_is_held_until_the_window_has_passed() {
        let mut debounce = debouncer();
        assert_eq!(
            debounce.push(InventoryDiff::added(usb("u1"), 1_000), 1_000),
            None
        );
        assert!(debounce.drain_ready(5_999).is_empty());
        assert_eq!(debounce.next_ready_in(2_000), Some(4_000));
        assert_eq!(
            debounce.drain_ready(6_000),
            vec![InventoryDiff::added(usb("u1"), 1_000)]
        );
        assert!(debounce.is_empty());
    }

    #[test]
    fn a_plug_and_unplug_within_the_window_reports_nothing() {
        let mut debounce = debouncer();
        debounce.push(InventoryDiff::added(usb("u1"), 1_000), 1_000);
        debounce.push(InventoryDiff::removed(usb("u1"), 3_000), 3_000);
        assert!(debounce.is_empty());
        assert!(debounce.drain_ready(60_000).is_empty());
    }

    #[test]
    fn an_unplug_and_replug_within_the_window_reports_nothing() {
        let mut debounce = debouncer();
        debounce.push(InventoryDiff::removed(usb("u1"), 1_000), 1_000);
        debounce.push(InventoryDiff::added(usb("u1"), 2_000), 2_000);
        assert!(debounce.drain_ready(60_000).is_empty());
    }

    #[test]
    fn hardware_modifications_merge_into_one_change() {
        let a = device("m1", DeviceClass::Monitor, "A");
        let b = device("m1", DeviceClass::Monitor, "B");
        let c = device("m1", DeviceClass::Monitor, "C");
        let change = |before: &DeviceInfo, after: &DeviceInfo, ts| HostChange::HardwareChanged {
            class: DeviceClass::Monitor,
            before: Some(before.clone()),
            after: Some(after.clone()),
            ts_unix_ms: ts,
        };
        let mut debounce = debouncer();
        debounce.push(change(&a, &b, 1_000), 1_000);
        debounce.push(change(&b, &c, 2_000), 2_000);
        assert_eq!(debounce.drain_ready(6_000), vec![change(&a, &c, 2_000)]);

        debounce.push(change(&a, &b, 10_000), 10_000);
        debounce.push(change(&b, &a, 11_000), 11_000);
        assert!(debounce.drain_ready(60_000).is_empty());
    }

    #[test]
    fn file_changes_pass_straight_through() {
        let file = HostChange::FileChanged {
            path: "/etc/hosts".into(),
            change: FileChangeKind::Modified,
            ts_unix_ms: 1,
        };
        let mut debounce = debouncer();
        assert_eq!(debounce.push(file.clone(), 1), Some(file));
        assert!(debounce.is_empty());
    }

    #[test]
    fn independent_devices_are_held_separately() {
        let mut debounce = debouncer();
        debounce.push(InventoryDiff::added(usb("u1"), 1_000), 1_000);
        debounce.push(InventoryDiff::added(usb("u2"), 4_000), 4_000);
        assert_eq!(debounce.drain_ready(6_000).len(), 1);
        assert_eq!(debounce.next_ready_in(6_000), Some(3_000));
    }
}
