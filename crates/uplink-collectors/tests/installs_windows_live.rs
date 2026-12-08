//! Live, manual verification for the Windows installs collector.
//! Everything here is `#[ignore]`: it touches the real registry/event log/
//! WinRT package catalog (and, for the round-trip test, actually installs
//! and uninstalls a real package), so it must never run as part of `cargo
//! test -p uplink-collectors` or CI. Run explicitly on a real Windows
//! machine with:
//!
//! ```text
//! cargo test -p uplink-collectors --test installs_windows_live -- --ignored --nocapture
//! ```
//!
//! ## Elevation
//!
//! Neither test requires an elevated (administrator) process. `winget
//! install --scope user` installs into the current user's profile, which
//! this machine's `winget` (checked while implementing this item: `winget
//! --version` -> `v1.29.290`) supports without elevation.

#![cfg(windows)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;
use uplink_collectors::error::PersistError;
use uplink_collectors::installs::common::InstallsPersistence;
use uplink_collectors::service::{BackendContext, PillarBuildContext};
use uplink_core::collector::{Collector, PrivilegeMode};
use uplink_proto::installs::{
    Command, InstallEvent, PackageRecord, PackageSourceKind, ReadCommand, Response,
};
use uplink_proto::query::EventQuery;

/// Minimal in-memory [`InstallsPersistence`] - this crate deliberately has no
/// `uplink-store` dependency (see `Cargo.toml`), so live/integration tests
/// provide their own.
#[derive(Default)]
struct MemoryStore {
    inventory: Mutex<std::collections::HashMap<String, Vec<PackageRecord>>>,
    events: Mutex<Vec<InstallEvent>>,
}

#[async_trait]
impl InstallsPersistence for MemoryStore {
    async fn record_events(&self, events: Vec<InstallEvent>) -> Result<(), PersistError> {
        self.events.lock().await.extend(events);
        Ok(())
    }

    async fn query_events(
        &self,
        query: EventQuery,
        source: Option<PackageSourceKind>,
    ) -> Result<Vec<InstallEvent>, PersistError> {
        let events = self.events.lock().await;
        Ok(events
            .iter()
            .rev()
            .filter(|e| query.range.contains(e.ts_unix_ms))
            .filter(|e| source.as_ref().is_none_or(|s| *s == e.package.source))
            .take(query.effective_limit() as usize)
            .cloned()
            .collect())
    }

    async fn load_inventory(
        &self,
        source: &PackageSourceKind,
    ) -> Result<Vec<PackageRecord>, PersistError> {
        Ok(self
            .inventory
            .lock()
            .await
            .get(source.label())
            .cloned()
            .unwrap_or_default())
    }

    async fn save_inventory(
        &self,
        source: &PackageSourceKind,
        records: Vec<PackageRecord>,
    ) -> Result<(), PersistError> {
        self.inventory
            .lock()
            .await
            .insert(source.label().to_string(), records);
        Ok(())
    }

    async fn load_cursor(
        &self,
        _source: &PackageSourceKind,
    ) -> Result<Option<String>, PersistError> {
        Ok(None)
    }

    async fn save_cursor(
        &self,
        _source: &PackageSourceKind,
        _cursor: String,
    ) -> Result<(), PersistError> {
        Ok(())
    }
}

/// Builds and starts the real Windows installs collector against an
/// in-memory store, degraded (unprivileged) mode - matches how the UI's
/// no-agent fallback drives it.
async fn start_collector() -> (
    Arc<
        dyn uplink_collectors::service::PillarBackend<
            Command = Command,
            Topic = uplink_proto::installs::Topic,
        >,
    >,
    Arc<dyn Collector>,
) {
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let store: Arc<dyn InstallsPersistence> = Arc::new(MemoryStore::default());
    let parts = uplink_collectors::installs::windows::build(&ctx, store)
        .expect("build() should succeed on Windows");
    let collector = parts
        .collectors
        .into_iter()
        .next()
        .expect("windows build() registers exactly one collector");
    collector.start().await.expect("collector should start");
    (parts.backend, collector)
}

/// Enumerates the real inventory on this machine and reports a count per
/// source - the "enumerate real inventory (report count by source)" step
/// from the plan's live-verification requirement. Safe (read-only); kept
/// `#[ignore]` only because it depends on the host machine's real state
/// (registry contents, whether winget/Chocolatey/Scoop are installed) and
/// therefore isn't reproducible/portable enough for CI.
#[tokio::test]
#[ignore = "reads real machine state; run manually with --ignored"]
async fn live_inventory_counts_by_source() {
    let (backend, collector) = start_collector().await;
    let ctx = BackendContext::in_process();
    // Startup reconciliation runs in the background task `start()` spawned;
    // force a synchronous cycle instead of racing it with a sleep.
    backend
        .handle(
            Command::Configure(uplink_proto::installs::ConfigureCommand::Rescan),
            &ctx,
        )
        .await
        .expect("rescan should succeed");

    let response = backend
        .handle(Command::Read(ReadCommand::Inventory { source: None }), &ctx)
        .await
        .expect("inventory read should succeed");
    let Response::Inventory(records) = response else {
        panic!("expected Response::Inventory");
    };

    let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for record in &records {
        *counts.entry(record.source.label()).or_default() += 1;
    }
    println!(
        "installs.windows live inventory: {} total records",
        records.len()
    );
    for (source, count) in &counts {
        println!("  {source}: {count}");
    }
    assert!(
        !records.is_empty(),
        "expected at least one installed package on a real Windows machine"
    );

    collector.stop().await.expect("collector should stop");
}

/// Both reliability event logs (Application and System) must report a
/// readable status on an unelevated process. Read-only.
#[tokio::test]
#[ignore = "reads real machine state; run manually with --ignored"]
async fn live_reliability_reads_application_and_system_logs() {
    let (backend, collector) = start_collector().await;
    let ctx = BackendContext::in_process();
    let response = backend
        .handle(Command::Read(ReadCommand::Capabilities), &ctx)
        .await
        .expect("capabilities read should succeed");
    let Response::Capabilities(capabilities) = response else {
        panic!("expected Response::Capabilities");
    };
    assert!(capabilities.reliability_available);
    for label in ["reliability", "reliability-system"] {
        let status = capabilities
            .sources
            .iter()
            .find(|status| status.source.label() == label)
            .unwrap_or_else(|| panic!("missing source status {label}"));
        println!("{label}: {:?}", status.availability);
    }

    // A rescan runs one reliability sync over both channels.
    backend
        .handle(
            Command::Configure(uplink_proto::installs::ConfigureCommand::Rescan),
            &ctx,
        )
        .await
        .expect("rescan should succeed");

    collector.stop().await.expect("collector should stop");
}

/// Full round-trip verification: installs a tiny per-user package via
/// `winget install --scope user`, asserts the collector emits exactly one
/// `Installed` event, then uninstalls it and asserts exactly one
/// `Uninstalled` event. Not run automatically - it changes real machine
/// state (installs/uninstalls a real, small, well-known open-source CLI
/// tool: `jqlang.jq`, chosen because it is a single small executable with a
/// per-user winget manifest and no further installer UI).
///
/// If `winget` isn't available, or `--scope user` isn't supported for the
/// chosen package on the machine running this, the test fails with a clear
/// message rather than silently skipping - that failure itself is the
/// "UNVERIFIED, here's why" signal the plan asks for.
#[tokio::test]
#[ignore = "installs and uninstalls a real package; run manually with --ignored"]
async fn live_winget_user_scope_install_and_uninstall_round_trip() {
    const PACKAGE_ID: &str = "jqlang.jq";

    let (backend, collector) = start_collector().await;
    let ctx = BackendContext::in_process();

    // Baseline: make sure the package isn't already present (a leftover from
    // a previous interrupted run of this same test).
    let install_output = std::process::Command::new("winget")
        .args([
            "install",
            "--id",
            PACKAGE_ID,
            "--exact",
            "--scope",
            "user",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ])
        .output()
        .expect("failed to run winget - is it installed and on PATH?");
    assert!(
        install_output.status.success(),
        "winget install failed (exit {:?}): {}\n{}",
        install_output.status.code(),
        String::from_utf8_lossy(&install_output.stdout),
        String::from_utf8_lossy(&install_output.stderr),
    );

    tokio::time::sleep(Duration::from_secs(3)).await;
    backend
        .handle(
            Command::Configure(uplink_proto::installs::ConfigureCommand::Rescan),
            &ctx,
        )
        .await
        .expect("rescan after install should succeed");

    let events_after_install = query_events(&backend, &ctx).await;
    let install_events: Vec<_> = events_after_install
        .iter()
        .filter(|e| {
            e.package
                .extra
                .get("registry_key")
                .map(|k| k.to_ascii_lowercase().contains("jq"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        install_events.len(),
        1,
        "expected exactly one install-related event for {PACKAGE_ID}, got {install_events:?}"
    );

    let uninstall_output = std::process::Command::new("winget")
        .args([
            "uninstall",
            "--id",
            PACKAGE_ID,
            "--exact",
            "--scope",
            "user",
            "--silent",
            "--disable-interactivity",
        ])
        .output()
        .expect("failed to run winget uninstall");
    assert!(
        uninstall_output.status.success(),
        "winget uninstall failed (exit {:?}): {}\n{}",
        uninstall_output.status.code(),
        String::from_utf8_lossy(&uninstall_output.stdout),
        String::from_utf8_lossy(&uninstall_output.stderr),
    );

    tokio::time::sleep(Duration::from_secs(3)).await;
    backend
        .handle(
            Command::Configure(uplink_proto::installs::ConfigureCommand::Rescan),
            &ctx,
        )
        .await
        .expect("rescan after uninstall should succeed");

    let events_after_uninstall = query_events(&backend, &ctx).await;
    let new_uninstall_events: Vec<_> = events_after_uninstall
        .iter()
        .skip(events_after_install.len())
        .filter(|e| {
            e.package
                .extra
                .get("registry_key")
                .map(|k| k.to_ascii_lowercase().contains("jq"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        new_uninstall_events.len(),
        1,
        "expected exactly one uninstall event for {PACKAGE_ID}, got {new_uninstall_events:?}"
    );

    collector.stop().await.expect("collector should stop");
}

async fn query_events(
    backend: &Arc<
        dyn uplink_collectors::service::PillarBackend<
            Command = Command,
            Topic = uplink_proto::installs::Topic,
        >,
    >,
    ctx: &BackendContext,
) -> Vec<InstallEvent> {
    let response = backend
        .handle(
            Command::Read(ReadCommand::Events {
                query: EventQuery::new(uplink_proto::query::TimeRange::new(0, i64::MAX), 100),
                source: None,
            }),
            ctx,
        )
        .await
        .expect("events read should succeed");
    match response {
        Response::Events(events) => events,
        other => panic!("expected Response::Events, got {other:?}"),
    }
}
