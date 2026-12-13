//! flatpak backend: covers both system (`/var/lib/flatpak`) and user
//! (`~/.local/share/flatpak`) installations by shelling out to
//! `flatpak list --system|--user --columns=application,version,branch,origin`
//! (a fixed column set, so output shape doesn't depend on the user's
//! terminal/locale). `flatpak` has no install/remove log of its own,
//! so this source is [`ChangeStrategy::Snapshot`] - the engine diffs
//! successive `inventory()` snapshots. Supplementing event timestamps with
//! `journalctl` entries (mentioned in the design doc) is not implemented:
//! snapshot-diff events use [`TimestampPrecision::Detected`], which is
//! already the correct precision for a snapshot-only source.

use std::sync::Arc;

use async_trait::async_trait;
use uplink_proto::installs::{
    InstallScope, PackageKey, PackageRecord, PackageSourceKind, SourceAvailability, SourceStatus,
};

use super::exec::{command_exists, CommandRunner, SystemCommandRunner};
use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, PackageSource};
use crate::installs::common::PackageIdentity;

const COLUMNS: &str = "application,version,branch,origin,size";

pub struct FlatpakSource {
    runner: Arc<dyn CommandRunner>,
}

impl FlatpakSource {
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

impl Default for FlatpakSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for FlatpakSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Flatpak
    }

    fn detect(&self) -> SourceStatus {
        let available = command_exists("flatpak");
        SourceStatus {
            source: self.kind(),
            availability: if available {
                SourceAvailability::Available
            } else {
                SourceAvailability::Unavailable {
                    reason: "flatpak not found".into(),
                }
            },
            live_changes: false,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Snapshot
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let system = self
            .runner
            .run(
                "flatpak",
                &["list", "--system", &format!("--columns={COLUMNS}")],
            )
            .await?;
        let user = self
            .runner
            .run(
                "flatpak",
                &["list", "--user", &format!("--columns={COLUMNS}")],
            )
            .await?;
        let mut records = parse_list(&system, InstallScope::System);
        records.extend(parse_list(
            &user,
            InstallScope::User {
                user: "current".into(),
            },
        ));
        Ok(records)
    }
}

/// Parses `flatpak list --columns=application,version,branch,origin,size` output.
/// The first line is the column header; flatpak always prints it for an
/// explicit `--columns` list, so it is unconditionally skipped.
fn parse_list(output: &str, scope: InstallScope) -> Vec<PackageRecord> {
    output
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let app_id = cols.next()?.trim();
            if app_id.is_empty() {
                return None;
            }
            let version = cols.next().map(str::trim).filter(|v| !v.is_empty());
            let branch = cols.next().map(str::trim).filter(|v| !v.is_empty());
            let origin = cols.next().map(str::trim).filter(|v| !v.is_empty());
            let size = cols.next().and_then(parse_size);
            let kind = PackageSourceKind::Flatpak;
            let mut record =
                PackageRecord::new(PackageKey::source_name(&kind, app_id), app_id, kind);
            record.version = version.map(str::to_string);
            record.size_bytes = size;
            record.scope = scope.clone();
            if let Some(branch) = branch {
                record.extra.insert("branch".into(), branch.to_string());
            }
            if let Some(origin) = origin {
                record.extra.insert("origin".into(), origin.to_string());
            }
            PackageIdentity::attach(&mut record);
            Some(record)
        })
        .collect()
}

/// Parses GLib `g_format_size` text (`"1.2 GB"`, `"512 bytes"`; decimal units,
/// the separator is often a no-break space) to approximate bytes.
fn parse_size(text: &str) -> Option<u64> {
    let text = text.replace('\u{a0}', " ");
    let (value, unit) = text.trim().split_once(' ')?;
    let multiplier = match unit.trim() {
        "byte" | "bytes" => 1.0,
        "kB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    let value: f64 = value.parse().ok()?;
    (value.is_finite() && value >= 0.0).then(|| (value * multiplier).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/installs/linux/flatpak")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn parses_system_and_user_flatpak_lists() {
        let system = parse_list(&fixture("system_list.tsv"), InstallScope::System);
        assert_eq!(system.len(), 2);
        assert_eq!(system[0].name, "org.videolan.VLC");
        assert_eq!(system[0].version.as_deref(), Some("3.0.20"));
        assert_eq!(system[0].extra["origin"], "flathub");
        assert_eq!(system[0].scope, InstallScope::System);
        assert_eq!(system[0].size_bytes, Some(79_900_000));
        assert_eq!(system[1].size_bytes, None);

        let user = parse_list(
            &fixture("user_list.tsv"),
            InstallScope::User {
                user: "current".into(),
            },
        );
        assert_eq!(user.len(), 1);
        assert_eq!(user[0].name, "com.spotify.Client");
        assert_eq!(
            user[0].scope,
            InstallScope::User {
                user: "current".into()
            }
        );
    }

    #[test]
    fn runtime_branches_merge_to_the_newest_branch_in_any_order() {
        use crate::installs::common::InventoryDiff;

        let listed = parse_list(&fixture("runtime_branches.tsv"), InstallScope::System);
        let mut reversed = listed.clone();
        reversed.reverse();
        let merged = InventoryDiff::merge(listed.clone());
        assert_eq!(merged, InventoryDiff::merge(reversed.clone()));
        let platform = merged
            .iter()
            .find(|r| r.name == "org.freedesktop.Platform")
            .unwrap();
        assert_eq!(platform.extra["branch"], "24.08");
        assert_eq!(
            platform.extra["identity"],
            "lx:flatpak:org.freedesktop.Platform:all"
        );
        assert!(InventoryDiff::new()
            .diff(
                &listed,
                &reversed,
                1,
                uplink_proto::installs::TimestampPrecision::Detected,
                &PackageSourceKind::Flatpak,
            )
            .is_empty());
    }

    #[test]
    fn size_text_parses_decimal_units_and_rejects_unknown_ones() {
        assert_eq!(parse_size("512 bytes"), Some(512));
        assert_eq!(parse_size("1.2\u{a0}GB"), Some(1_200_000_000));
        assert_eq!(parse_size("3.4 kB"), Some(3_400));
        assert_eq!(parse_size("-"), None);
        assert_eq!(parse_size("7 KiB"), None);
    }

    #[tokio::test]
    async fn inventory_merges_system_and_user_via_the_injected_runner() {
        let runner = Arc::new(
            crate::installs::linux::exec::FixedCommandRunner::new()
                .with(
                    format!("flatpak list --system --columns={COLUMNS}"),
                    fixture("system_list.tsv"),
                )
                .with(
                    format!("flatpak list --user --columns={COLUMNS}"),
                    fixture("user_list.tsv"),
                ),
        );
        let source = FlatpakSource::with_runner(runner);
        let inventory = source.inventory().await.unwrap();
        assert_eq!(inventory.len(), 3);
    }
}
