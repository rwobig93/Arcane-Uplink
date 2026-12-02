//! Suppresses devices that flap: a plug and unplug (or the reverse) inside
//! the window cancels out and reports nothing.

use std::collections::BTreeMap;
use std::time::Duration;

use uplink_proto::host_changes::{DeviceInfo, HostChange};
use uplink_proto::query::UnixMs;

use super::diff::InventoryDiff;

pub const DEFAULT_DEBOUNCE: Duration = Duration::from_secs(5);

/// The device-side view of a pending change: what the device was before the
/// first change in the window and what it is after the latest.
#[derive(Debug, Clone)]
struct Pending {
    before: Option<DeviceInfo>,
    after: Option<DeviceInfo>,
    first_ms: UnixMs,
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
/// Time is passed in, never read, so behaviour is deterministic.
#[derive(Debug)]
pub struct Debouncer {
    window_ms: UnixMs,
    pending: BTreeMap<String, Pending>,
}

impl Debouncer {
    pub fn new(window: Duration) -> Self {
        Self {
            window_ms: UnixMs::try_from(window.as_millis()).unwrap_or(UnixMs::MAX),
            pending: BTreeMap::new(),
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
        match self.pending.remove(&id) {
            None => {
                self.pending.insert(
                    id,
                    Pending {
                        before,
                        after,
                        first_ms: now_ms,
                        ts_unix_ms,
                    },
                );
            }
            Some(held) => {
                let merged = Pending {
                    before: held.before,
                    after,
                    first_ms: held.first_ms,
                    ts_unix_ms,
                };
                if merged.change().is_some() {
                    self.pending.insert(id, merged);
                }
            }
        }
        None
    }

    /// The held changes that have waited out the window, oldest first.
    pub fn drain_ready(&mut self, now_ms: UnixMs) -> Vec<HostChange> {
        let ready: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, held)| now_ms.saturating_sub(held.first_ms) >= self.window_ms)
            .map(|(id, _)| id.clone())
            .collect();
        let mut held: Vec<Pending> = ready
            .into_iter()
            .filter_map(|id| self.pending.remove(&id))
            .collect();
        held.sort_by_key(|held| held.first_ms);
        held.iter().filter_map(Pending::change).collect()
    }

    /// Milliseconds until the next held change is ready, `None` if nothing
    /// is held.
    pub fn next_ready_in(&self, now_ms: UnixMs) -> Option<UnixMs> {
        self.pending
            .values()
            .map(|held| (held.first_ms + self.window_ms - now_ms).max(0))
            .min()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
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
