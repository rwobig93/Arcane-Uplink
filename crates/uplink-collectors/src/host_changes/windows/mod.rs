//! Windows inventory sources (USB, GPU, disks, NICs, monitors, RAM).
//!
//! One source per device class so a failing enumeration of one class never
//! hides the others. All of them share one device-notification registration
//! that asks the collector for an immediate rescan; the collector's periodic
//! scan remains the fallback when registration is unavailable.

mod inventory;
mod notify;

use std::sync::Arc;

use async_trait::async_trait;
use uplink_proto::host_changes::{DeviceClass, DeviceInfo};

use crate::host_changes::common::{InventorySource, ScanWake, SourceError};
use inventory::{HostProbe, Inventory, SetupDiProbe};
use notify::{DeviceNotifier, Registration};

const SOURCES: [(&str, &[DeviceClass]); 6] = [
    ("windows_usb", &[DeviceClass::Usb]),
    ("windows_gpu", &[DeviceClass::Gpu]),
    ("windows_disk", &[DeviceClass::Disk]),
    ("windows_nic", &[DeviceClass::Nic]),
    ("windows_monitor", &[DeviceClass::Monitor]),
    ("windows_ram", &[DeviceClass::Ram]),
];

/// The sources this OS provides, started by the host-changes collector.
pub fn sources() -> Vec<Arc<dyn InventorySource>> {
    sources_with(Arc::new(SetupDiProbe), Arc::new(DeviceNotifier::new()))
}

fn sources_with(
    probe: Arc<dyn HostProbe>,
    notifier: Arc<DeviceNotifier>,
) -> Vec<Arc<dyn InventorySource>> {
    SOURCES
        .iter()
        .map(|&(name, classes)| {
            Arc::new(ClassSource {
                name,
                classes,
                probe: probe.clone(),
                notifier: notifier.clone(),
            }) as Arc<dyn InventorySource>
        })
        .collect()
}

struct ClassSource {
    name: &'static str,
    classes: &'static [DeviceClass],
    probe: Arc<dyn HostProbe>,
    notifier: Arc<DeviceNotifier>,
}

#[async_trait]
impl InventorySource for ClassSource {
    fn name(&self) -> &'static str {
        self.name
    }

    fn classes(&self) -> &'static [DeviceClass] {
        self.classes
    }

    async fn scan(&self) -> Result<Vec<DeviceInfo>, SourceError> {
        let probe = self.probe.clone();
        let class = self.classes[0];
        tokio::task::spawn_blocking(move || Inventory::scan(probe.as_ref(), class))
            .await
            .map_err(|err| SourceError(format!("inventory task failed: {err}")))?
    }

    fn attach(&self, wake: ScanWake) {
        self.notifier
            .start(wake, |wake| Registration::register(wake).map(Some));
    }
}

#[cfg(test)]
mod tests {
    use super::inventory::tests::row;
    use super::inventory::{PnpQuery, PnpRow};
    use super::*;

    struct FakeProbe {
        usb: Vec<PnpRow>,
    }

    impl HostProbe for FakeProbe {
        fn pnp_rows(&self, query: PnpQuery) -> Result<Vec<PnpRow>, SourceError> {
            match query {
                PnpQuery::Usb => Ok(self.usb.clone()),
                _ => Err(SourceError("unavailable".into())),
            }
        }

        fn total_memory_bytes(&self) -> u64 {
            16 << 30
        }
    }

    fn fake_sources() -> Vec<Arc<dyn InventorySource>> {
        let probe = Arc::new(FakeProbe {
            usb: vec![row("USB\\VID_1&PID_2\\3", "Stick")],
        });
        sources_with(probe, Arc::new(DeviceNotifier::new()))
    }

    #[test]
    fn one_source_per_class_covering_every_hardware_class() {
        let classes: Vec<_> = fake_sources()
            .iter()
            .flat_map(|s| s.classes().iter().copied())
            .collect();
        assert_eq!(
            classes,
            [
                DeviceClass::Usb,
                DeviceClass::Gpu,
                DeviceClass::Disk,
                DeviceClass::Nic,
                DeviceClass::Monitor,
                DeviceClass::Ram
            ]
        );
    }

    #[tokio::test]
    async fn a_failing_class_does_not_fail_the_others() {
        let sources = fake_sources();
        assert_eq!(sources[0].scan().await.unwrap().len(), 1);
        assert!(sources[1].scan().await.is_err());
        assert_eq!(sources[5].scan().await.unwrap()[0].class, DeviceClass::Ram);
    }
}
