//! AppImage backend: a heuristic, explicitly `managed = false` source.
//! Scans `~/Applications`, `~/.local/bin` and `~/Downloads` for `*.AppImage`
//! files, and `~/.local/share/applications` for AppImageKit-generated
//! `.desktop` launcher entries (identified by an `X-AppImage-Identifier=`
//! key, which AppImageLauncher/appimaged always write). inotify-watches all
//! of them so a drop/delete triggers an immediate re-scan.
//!
//! Per the plan's caveats: these events are *never* merged into a managed
//! package identity ([`InventoryDiff::merge`] already refuses to merge a
//! `managed = false` record into a `managed = true` one with the same key),
//! and callers must always label them "unmanaged" in UI-facing data.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Notify;
use uplink_proto::installs::{
    PackageKey, PackageRecord, PackageSourceKind, SourceAvailability, SourceStatus,
};

use super::watch::FileWatcher;
use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, PackageSource};

/// Default watch directories, relative to `$HOME`.
pub const DEFAULT_APPIMAGE_DIRS: &[&str] = &["Applications", ".local/bin", "Downloads"];
const DESKTOP_ENTRY_DIR: &str = ".local/share/applications";

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub struct AppImageSource {
    watch_dirs: Vec<PathBuf>,
    desktop_dir: PathBuf,
    signal: Arc<Notify>,
    watching: bool,
}

impl AppImageSource {
    pub fn new() -> Self {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("/root"));
        let watch_dirs = DEFAULT_APPIMAGE_DIRS.iter().map(|d| home.join(d)).collect();
        Self::with_dirs(watch_dirs, home.join(DESKTOP_ENTRY_DIR))
    }

    pub fn with_dirs(watch_dirs: Vec<PathBuf>, desktop_dir: PathBuf) -> Self {
        let signal = Arc::new(Notify::new());
        let mut all: Vec<PathBuf> = watch_dirs.clone();
        all.push(desktop_dir.clone());
        let watching = FileWatcher::watch(&all, signal.clone()).is_ok();
        Self {
            watch_dirs,
            desktop_dir,
            signal,
            watching,
        }
    }
}

impl Default for AppImageSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for AppImageSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::AppImage
    }

    fn detect(&self) -> SourceStatus {
        SourceStatus {
            source: self.kind(),
            // Always "available": an empty/missing watch directory just
            // means zero AppImages today, not that the heuristic can't run.
            availability: SourceAvailability::Available,
            live_changes: self.watching,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Snapshot
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let watch_dirs = self.watch_dirs.clone();
        let desktop_dir = self.desktop_dir.clone();
        tokio::task::spawn_blocking(move || Ok(scan(&watch_dirs, &desktop_dir)))
            .await
            .map_err(|err| SourceError::Io(err.to_string()))?
    }

    fn change_signal(&self) -> Option<Arc<Notify>> {
        Some(self.signal.clone())
    }
}

fn scan(watch_dirs: &[PathBuf], desktop_dir: &Path) -> Vec<PackageRecord> {
    let mut records = Vec::new();
    for dir in watch_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_appimage(&path) {
                continue;
            }
            records.push(record_for(&path));
        }
    }
    if let Ok(entries) = std::fs::read_dir(desktop_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if let Some(target) = appimage_desktop_target(&path) {
                records.push(record_for(&target));
            }
        }
    }
    records.sort_by(|a, b| a.key.cmp(&b.key));
    records.dedup_by(|a, b| a.key == b.key);
    records
}

fn is_appimage(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("appimage"))
        .unwrap_or(false)
}

/// AppImageLauncher/appimaged always write `X-AppImage-Identifier=` and
/// `Exec=` (pointing at the integrated copy) into generated `.desktop`
/// files; a `.desktop` file without that key was hand-written for something
/// else and is ignored.
fn appimage_desktop_target(desktop_file: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(desktop_file).ok()?;
    if !content
        .lines()
        .any(|l| l.starts_with("X-AppImage-Identifier="))
    {
        return None;
    }
    let exec_line = content.lines().find(|l| l.starts_with("Exec="))?;
    let exec = exec_line.trim_start_matches("Exec=").trim();
    let path = exec.split_whitespace().next()?.trim_matches('"');
    Some(PathBuf::from(path))
}

fn record_for(path: &Path) -> PackageRecord {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("appimage")
        .to_string();
    let kind = PackageSourceKind::AppImage;
    let mut record = PackageRecord::new(PackageKey::source_name(&kind, &name), &name, kind);
    record.managed = false;
    record.install_location = Some(path.display().to_string());
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "uplink-installs-linux-appimage-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_appimage_files_in_watch_dirs_and_marks_unmanaged() {
        let dir = scratch("scan-dirs");
        fs::write(dir.join("MyApp-1.2.3.AppImage"), b"fake").unwrap();
        fs::write(dir.join("readme.txt"), b"not an appimage").unwrap();
        let desktop_dir = scratch("scan-desktop-empty");

        let records = scan(std::slice::from_ref(&dir), &desktop_dir);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "MyApp-1.2.3");
        assert!(!records[0].managed);
        assert_eq!(
            records[0].install_location.as_deref(),
            Some(
                dir.join("MyApp-1.2.3.AppImage")
                    .display()
                    .to_string()
                    .as_str()
            )
        );

        fs::remove_dir_all(&dir).ok();
        fs::remove_dir_all(&desktop_dir).ok();
    }

    #[test]
    fn resolves_appimagelauncher_desktop_entries_and_ignores_unrelated_ones() {
        let empty_watch = scratch("scan-empty-watch");
        let desktop_dir = scratch("scan-desktop-entries");
        let target = empty_watch.join("Integrated.AppImage");
        fs::write(&target, b"fake").unwrap();
        fs::write(
            desktop_dir.join("integrated.desktop"),
            format!(
                "[Desktop Entry]\nName=Integrated\nExec=\"{}\" %U\nX-AppImage-Identifier=abc123\n",
                target.display()
            ),
        )
        .unwrap();
        fs::write(
            desktop_dir.join("unrelated.desktop"),
            "[Desktop Entry]\nName=Firefox\nExec=firefox %U\n",
        )
        .unwrap();

        let records = scan(&[], &desktop_dir);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "Integrated");

        fs::remove_dir_all(&empty_watch).ok();
        fs::remove_dir_all(&desktop_dir).ok();
    }

    #[tokio::test]
    async fn inventory_never_reports_a_managed_appimage_record() {
        let dir = scratch("scan-managed-flag");
        fs::write(dir.join("Tool.AppImage"), b"fake").unwrap();
        let desktop_dir = scratch("scan-managed-flag-desktop");

        let source = AppImageSource::with_dirs(vec![dir.clone()], desktop_dir.clone());
        let inventory = source.inventory().await.unwrap();
        assert!(inventory.iter().all(|r| !r.managed));

        fs::remove_dir_all(&dir).ok();
        fs::remove_dir_all(&desktop_dir).ok();
    }
}
