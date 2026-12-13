//! The demo `host_changes` pillar: a fixed device inventory and the changes
//! the event log shows for it.

use async_trait::async_trait;
use uplink_collectors::service::{BackendContext, PillarBackend};
use uplink_proto::error::RemoteError;
use uplink_proto::host_changes::{
    Command, DeviceClass, DeviceInfo, FileChangeKind, HostChange, ReadCommand, Response, Topic,
};

use super::catalog::DEVICES;

const HOUR_MS: i64 = 3_600_000;

fn device(index: usize) -> DeviceInfo {
    let demo = &DEVICES[index];
    DeviceInfo {
        id: demo.id.to_owned(),
        class: DeviceClass::from_id(demo.class).unwrap_or(DeviceClass::Other),
        name: demo.name.to_owned(),
        details: Some(demo.details.to_owned()),
    }
}

pub fn inventory() -> Vec<DeviceInfo> {
    (0..DEVICES.len()).map(device).collect()
}

/// Changes recorded in the event log, newest first.
pub fn changes(now: i64) -> Vec<HostChange> {
    let mut old_gpu = device(0);
    old_gpu.name = "Contoso Graphics 3060".to_owned();
    vec![
        HostChange::DeviceAdded {
            device: device(5),
            ts_unix_ms: now - 30 * HOUR_MS,
        },
        HostChange::FileChanged {
            path: r"C:\Windows\System32\drivers\etc\hosts".to_owned(),
            change: FileChangeKind::Modified,
            ts_unix_ms: now - 52 * HOUR_MS,
        },
        HostChange::HardwareChanged {
            class: DeviceClass::Gpu,
            before: Some(old_gpu),
            after: Some(device(0)),
            ts_unix_ms: now - 20 * 24 * HOUR_MS,
        },
    ]
}

pub struct DemoHostChanges;

#[async_trait]
impl PillarBackend for DemoHostChanges {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        match command {
            Command::Read(ReadCommand::Inventory) => Ok(Response::Inventory(inventory())),
        }
    }

    async fn subscribe(
        &self,
        topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<tokio::sync::mpsc::Receiver<Topic>, RemoteError> {
        match topic {}
    }
}
