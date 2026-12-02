//! Linux inventory sources (USB, GPU, disks, NICs, monitors, RAM).
//!
//! One source enumerates sysfs/procfs. A kernel uevent listener asks the
//! collector for an immediate rescan on hot-plug; if the netlink socket is
//! unavailable the collector's periodic scan still picks changes up.

mod inventory;
mod netlink;
mod uevent;

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::task::JoinHandle;
use uplink_proto::host_changes::{DeviceClass, DeviceInfo};

use crate::host_changes::common::{InventorySource, ScanWake, SourceError};

use self::inventory::Inventory;
use self::netlink::UeventSocket;

const CLASSES: &[DeviceClass] = &[
    DeviceClass::Usb,
    DeviceClass::Gpu,
    DeviceClass::Disk,
    DeviceClass::Nic,
    DeviceClass::Monitor,
    DeviceClass::Ram,
];

/// The sources this OS provides, started by the host-changes collector.
pub fn sources() -> Vec<Arc<dyn InventorySource>> {
    vec![Arc::new(SysfsSource::new(Inventory::system()))]
}

struct SysfsSource {
    inventory: Inventory,
    listener: Mutex<Option<JoinHandle<()>>>,
}

impl SysfsSource {
    fn new(inventory: Inventory) -> Self {
        Self {
            inventory,
            listener: Mutex::new(None),
        }
    }

    /// Runs until the socket fails; the collector's periodic scan covers the
    /// time after that.
    async fn listen(wake: ScanWake) {
        let socket = match UeventSocket::open() {
            Ok(socket) => socket,
            Err(error) => {
                tracing::warn!(%error, "uevent socket unavailable, relying on periodic scans");
                return;
            }
        };
        loop {
            match socket.recv().await {
                Ok(Some(event)) if event.warrants_rescan() => wake.notify(),
                Ok(_) => {}
                Err(error) if error.raw_os_error() == Some(libc::ENOBUFS) => {
                    // Events were dropped; a scan recovers whatever they said.
                    wake.notify();
                }
                Err(error) => {
                    tracing::warn!(%error, "uevent socket failed, relying on periodic scans");
                    return;
                }
            }
        }
    }
}

impl Drop for SysfsSource {
    fn drop(&mut self) {
        if let Some(handle) = self.listener.get_mut().take() {
            handle.abort();
        }
    }
}

#[async_trait]
impl InventorySource for SysfsSource {
    fn name(&self) -> &'static str {
        "linux-sysfs"
    }

    fn classes(&self) -> &'static [DeviceClass] {
        CLASSES
    }

    async fn scan(&self) -> Result<Vec<DeviceInfo>, SourceError> {
        let inventory = self.inventory.clone();
        tokio::task::spawn_blocking(move || inventory.scan())
            .await
            .map_err(|e| SourceError(format!("sysfs scan task failed: {e}")))?
            .map_err(|e| SourceError(format!("sysfs scan failed: {e}")))
    }

    fn attach(&self, wake: ScanWake) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut listener = self.listener.lock();
        if let Some(previous) = listener.take() {
            previous.abort();
        }
        *listener = Some(runtime.spawn(Self::listen(wake)));
    }
}
