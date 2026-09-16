//! rpm-ostree backend: enhanced/optional source for immutable distros
//! (Silverblue, Kinoite). Runs `rpm-ostree status --json` and reports the
//! booted deployment's package set as the current inventory; the engine's
//! [`ChangeStrategy::Snapshot`] diff turns successive polls into events as
//! the booted deployment's package list changes across upgrades/layers.
//! Optional: `detect()` reports `Unavailable` (not `Degraded`) when the
//! `rpm-ostree` binary is absent, so a missing enhanced source never lowers
//! overall installs pillar health - see the "Caveats" section of the plan.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use uplink_proto::installs::{
    PackageKey, PackageRecord, PackageSourceKind, SourceAvailability, SourceStatus,
};

use super::exec::{command_exists, CommandRunner, SystemCommandRunner};
use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, PackageSource};

#[derive(Debug, Deserialize)]
struct Status {
    deployments: Vec<Deployment>,
}

#[derive(Debug, Deserialize)]
struct Deployment {
    booted: bool,
    version: Option<String>,
    checksum: Option<String>,
    origin: Option<String>,
    #[serde(default)]
    packages: Vec<String>,
}

pub struct RpmOstreeSource {
    runner: Arc<dyn CommandRunner>,
}

impl RpmOstreeSource {
    pub fn new() -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
        }
    }

    #[cfg(test)]
    fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self { runner }
    }
}

impl Default for RpmOstreeSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for RpmOstreeSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::RpmOstree
    }

    fn detect(&self) -> SourceStatus {
        let available = command_exists("rpm-ostree");
        SourceStatus {
            source: self.kind(),
            availability: if available {
                SourceAvailability::Available
            } else {
                SourceAvailability::Unavailable {
                    reason: "rpm-ostree not found (not an ostree-based system)".into(),
                }
            },
            live_changes: false,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Snapshot
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let output = self.runner.run("rpm-ostree", &["status", "--json"]).await?;
        parse_status(&output)
    }
}

fn parse_status(output: &str) -> Result<Vec<PackageRecord>, SourceError> {
    let status: Status =
        serde_json::from_str(output).map_err(|err| SourceError::Parse(err.to_string()))?;
    let Some(booted) = status.deployments.into_iter().find(|d| d.booted) else {
        return Ok(Vec::new());
    };
    let kind = PackageSourceKind::RpmOstree;
    Ok(booted
        .packages
        .into_iter()
        .map(|name| {
            let mut record =
                PackageRecord::new(PackageKey::source_name(&kind, &name), &name, kind.clone());
            record.version = booted.version.clone();
            if let Some(checksum) = &booted.checksum {
                record
                    .extra
                    .insert("deployment_checksum".into(), checksum.clone());
            }
            if let Some(origin) = &booted.origin {
                record.extra.insert("origin".into(), origin.clone());
            }
            record
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture() -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/installs/linux/rpm_ostree/status.json"),
        )
        .unwrap()
    }

    #[test]
    fn reads_only_the_booted_deployments_packages() {
        let records = parse_status(&fixture()).unwrap();
        assert_eq!(records.len(), 2);
        let names: Vec<_> = records.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["vim-enhanced", "htop"]);
        assert_eq!(records[0].version.as_deref(), Some("39.20240115.0"));
        assert_eq!(records[0].extra["deployment_checksum"], "aaaa1111bbbb2222");
    }

    #[tokio::test]
    async fn inventory_uses_the_injected_command_runner() {
        let runner = Arc::new(
            crate::installs::linux::exec::FixedCommandRunner::new()
                .with("rpm-ostree status --json", fixture()),
        );
        let source = RpmOstreeSource::with_runner(runner);
        let inventory = source.inventory().await.unwrap();
        assert_eq!(inventory.len(), 2);
    }
}
