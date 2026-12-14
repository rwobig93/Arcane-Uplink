//! Demo data mode (`uplink-agent console --demo`, cargo feature `demo-data`).
//!
//! Every pillar that would read the host serves a fixed, fictional data set
//! instead, so documentation screenshots are deterministic and show nothing
//! about the machine they were taken on. Values are functions of the clock
//! through seeded signals; nothing is recorded or random. The pillars that
//! only consume other pillars' data (alerts, events, updates, agent) are the
//! real ones: alert rules, alert history, event settings and the event log
//! are seeded into the scratch store.
//!
//! `ARCANE_UPLINK_DEMO_VARIANT=no-cpu-sensor` serves a machine without a CPU
//! temperature source (see [`DemoVariant`]).
//!
//! Not covered: the Storage tab scans a folder from the app side and has no
//! agent data, and the updates pillar stays idle (checks are off), so no
//! release feed is contacted or shown.

mod catalog;
mod host_changes;
mod installs;
mod network;
mod reachability;
mod resources;
mod seed;
mod signal;
mod stream;

use std::path::Path;

use anyhow::Context;
use tokio::sync::watch;
use uplink_collectors::host_changes::common::BaselineStore;
use uplink_collectors::service::PillarParts;
use uplink_proto::network::GeoIpStatus;

use super::pillars::{PillarFactories, PillarFactory};

pub use seed::DemoSeed;

/// Written into a data directory the demo agent has claimed. Its presence is
/// the only thing that lets the demo agent reuse a non-empty directory, so a
/// real store is never written to.
pub const MARKER_FILE: &str = "arcane-uplink-demo-data.marker";

/// The instant demo data is generated for.
#[derive(Debug, Clone, Copy, Default)]
pub struct DemoClock {
    fixed_unix_ms: Option<i64>,
}

impl DemoClock {
    pub fn system() -> Self {
        Self::default()
    }

    pub fn fixed(unix_ms: i64) -> Self {
        Self {
            fixed_unix_ms: Some(unix_ms),
        }
    }

    pub fn now_ms(&self) -> i64 {
        self.fixed_unix_ms
            .unwrap_or_else(uplink_core::time::now_unix_ms)
    }
}

/// Which fictional machine the demo agent describes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DemoVariant {
    #[default]
    Standard,
    /// PawnIO is not installed, so the CPU package and board temperatures are
    /// missing and the sensor reports how to enable them.
    NoCpuSensor,
}

impl DemoVariant {
    /// Environment variable that picks the variant for `console --demo`.
    pub const ENV: &'static str = "ARCANE_UPLINK_DEMO_VARIANT";

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim() {
            "" | "standard" => Some(Self::Standard),
            "no-cpu-sensor" => Some(Self::NoCpuSensor),
            _ => None,
        }
    }

    /// The variant named by [`Self::ENV`]; unset means [`Self::Standard`].
    pub fn from_env() -> anyhow::Result<Self> {
        match std::env::var(Self::ENV) {
            Ok(name) => Self::parse(&name).with_context(|| {
                format!(
                    "{} must be 'standard' or 'no-cpu-sensor', got '{name}'",
                    Self::ENV
                )
            }),
            Err(_) => Ok(Self::Standard),
        }
    }
}

pub struct DemoMode;

impl DemoMode {
    /// Marks `dir` as a demo data directory, creating it when missing.
    /// Refuses a directory that holds anything without the marker.
    pub fn claim_data_dir(dir: &Path) -> anyhow::Result<()> {
        let marker = dir.join(MARKER_FILE);
        if marker.is_file() {
            return Ok(());
        }
        match std::fs::read_dir(dir) {
            Ok(mut entries) => anyhow::ensure!(
                entries.next().is_none(),
                "{} is not empty and was not created by --demo; refusing to use it so a real \
                 store is never written to",
                dir.display()
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
            }
            Err(err) => {
                return Err(err).with_context(|| format!("reading {}", dir.display()));
            }
        }
        std::fs::write(&marker, "Demo data only; safe to delete.\n")
            .with_context(|| format!("writing {}", marker.display()))
    }

    /// Demo backends for the four collector pillars; no collector is started.
    pub fn factories(clock: DemoClock) -> PillarFactories {
        Self::factories_for(clock, DemoVariant::Standard)
    }

    /// [`Self::factories`] for the machine `variant` describes.
    pub fn factories_for(clock: DemoClock, variant: DemoVariant) -> PillarFactories {
        PillarFactories {
            resources: Box::new(move |_, _| {
                Ok(PillarParts::new(resources::DemoResources::new(
                    clock, variant,
                )))
            }),
            installs: Box::new(move |_, _| {
                Ok(PillarParts::new(installs::DemoInstalls::new(clock)))
            }),
            network: Box::new(move |_, _| Ok(PillarParts::new(network::DemoNetwork::new(clock)))),
            reachability: Box::new(move |_, _| {
                Ok(PillarParts::new(reachability::DemoReachability::new(clock)))
            }),
        }
    }

    /// The demo `host_changes` pillar, which `PillarRegistrar` registers
    /// outside [`PillarFactories`].
    pub fn host_changes_factory() -> PillarFactory<
        dyn BaselineStore,
        uplink_proto::host_changes::Command,
        uplink_proto::host_changes::Topic,
    > {
        Box::new(|_, _| Ok(PillarParts::new(host_changes::DemoHostChanges)))
    }

    /// A GeoIP database that is always present, so the network pillar does
    /// not report the databases as missing.
    pub fn geoip_status() -> watch::Receiver<GeoIpStatus> {
        watch::channel(GeoIpStatus::Present {
            city_age_secs: Some(86_400),
            asn_age_secs: Some(86_400),
            city_present: true,
            asn_present: true,
        })
        .1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_parse_by_name() {
        assert_eq!(DemoVariant::parse(""), Some(DemoVariant::Standard));
        assert_eq!(DemoVariant::parse("standard"), Some(DemoVariant::Standard));
        assert_eq!(
            DemoVariant::parse(" no-cpu-sensor "),
            Some(DemoVariant::NoCpuSensor)
        );
        assert_eq!(DemoVariant::parse("other"), None);
    }
}
