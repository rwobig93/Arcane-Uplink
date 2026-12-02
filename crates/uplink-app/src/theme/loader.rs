//! Custom theme files: read `<config>/themes/*.json`, validate against the registry, and
//! watch the directory so edits show up live.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use super::registry::{ThemeIssue, ThemeRegistry};
use super::spec::{ThemeError, ThemeSpec};

/// Directory name under the app config dir that holds custom themes.
pub const THEMES_DIR: &str = "themes";

/// One file as read from disk, before validation.
#[derive(Debug, Clone)]
pub struct RawThemeFile {
    pub path: PathBuf,
    pub content: Result<Value, ThemeError>,
}

/// Validated custom themes plus everything that was rejected or adjusted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadReport {
    pub themes: Vec<ThemeSpec>,
    pub errors: Vec<ThemeIssue>,
    pub warnings: Vec<ThemeIssue>,
}

impl LoadReport {
    /// Resolves `files` against the builtins (and each other) and applies the id rules.
    pub fn build(files: Vec<RawThemeFile>, registry: &ThemeRegistry) -> Self {
        let mut report = Self::default();

        let mut by_id: BTreeMap<String, &Value> = BTreeMap::new();
        for file in &files {
            if let Ok(value) = &file.content {
                if let Some(id) = value.get("id").and_then(Value::as_str) {
                    if !registry.is_builtin(id) {
                        by_id.entry(id.to_owned()).or_insert(value);
                    }
                }
            }
        }
        let lookup = |id: &str| registry.builtin_raw(id).or_else(|| by_id.get(id).copied());

        let mut seen: Vec<String> = Vec::new();
        for file in &files {
            let path = Some(file.path.clone());
            let raw = match &file.content {
                Ok(raw) => raw,
                Err(error) => {
                    report.errors.push(ThemeIssue::new(path, error));
                    continue;
                }
            };
            let Some(id) = raw.get("id").and_then(Value::as_str) else {
                report
                    .errors
                    .push(ThemeIssue::new(path, &ThemeError::MissingId));
                continue;
            };
            if registry.is_builtin(id) {
                let error = ThemeError::ShadowsBuiltin(id.to_owned());
                report.errors.push(ThemeIssue::new(path, &error));
                continue;
            }
            if seen.iter().any(|s| s == id) {
                let error = ThemeError::Duplicate(id.to_owned());
                report.errors.push(ThemeIssue::new(path, &error));
                continue;
            }
            match ThemeSpec::resolve(raw, &lookup) {
                Ok(resolved) => {
                    seen.push(resolved.spec.id.clone());
                    for warning in resolved.warnings {
                        report.warnings.push(ThemeIssue {
                            file: path.clone(),
                            message: warning,
                        });
                    }
                    report.themes.push(resolved.spec);
                }
                Err(error) => report.errors.push(ThemeIssue::new(path, &error)),
            }
        }
        report
    }
}

#[derive(Debug, Clone)]
pub struct ThemeLoader {
    dir: PathBuf,
}

impl ThemeLoader {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Loader for `<app config dir>/themes`, if the platform has a config dir.
    pub fn for_app() -> Option<Self> {
        uplink_host::paths::app_config_dir().map(|dir| Self::new(dir.join(THEMES_DIR)))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Reads every `*.json` file in the directory in name order. A missing directory is empty.
    pub fn read(&self) -> Vec<RawThemeFile> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| is_theme_file(p))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let content = std::fs::read_to_string(&path)
                    .map_err(|e| ThemeError::Io(e.to_string()))
                    .and_then(|text| {
                        serde_json::from_str(&text).map_err(|e| ThemeError::Invalid(e.to_string()))
                    });
                RawThemeFile { path, content }
            })
            .collect()
    }

    pub fn load(&self, registry: &ThemeRegistry) -> LoadReport {
        LoadReport::build(self.read(), registry)
    }
}

fn is_theme_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

/// Sent whenever a theme file may have changed; the receiver reloads the whole directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeReload {
    pub paths: Vec<PathBuf>,
}

/// Keeps a directory watch alive; dropping it stops the watch.
pub struct ThemeWatcher {
    _watcher: RecommendedWatcher,
}

impl ThemeWatcher {
    /// Creates `dir` if needed and starts forwarding change notifications to `tx`.
    pub fn start(dir: &Path, tx: UnboundedSender<ThemeReload>) -> notify::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else { return };
                if !matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                ) {
                    return;
                }
                let paths: Vec<PathBuf> = event
                    .paths
                    .into_iter()
                    .filter(|p| is_theme_file(p))
                    .collect();
                if !paths.is_empty() {
                    let _ = tx.send(ThemeReload { paths });
                }
            })?;
        watcher.watch(dir, RecursiveMode::NonRecursive)?;
        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "uplink-theme-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(dir: &TempDir, name: &str, body: &str) {
        std::fs::write(dir.0.join(name), body).unwrap();
    }

    #[test]
    fn loads_valid_and_reports_bad_files_without_crashing() {
        let dir = TempDir::new("load");
        write(
            &dir,
            "good.json",
            r##"{"id":"mine","name":"Mine","extends":"glass","palette":{"accent":"#ff00ff"}}"##,
        );
        write(
            &dir,
            "badcolour.json",
            r##"{"id":"bad","palette":{"accent":"red"}}"##,
        );
        write(&dir, "shadow.json", r#"{"id":"glass"}"#);
        write(&dir, "garbage.json", "{ not json");
        write(&dir, "ignored.txt", "x");
        let registry = ThemeRegistry::builtin();
        let report = ThemeLoader::new(&dir.0).load(&registry);
        assert_eq!(report.themes.len(), 1);
        assert_eq!(report.themes[0].id, "mine");
        assert_eq!(report.errors.len(), 3);
        assert!(report
            .errors
            .iter()
            .any(|e| e.message.contains("builtin") && e.file.is_some()));
        assert!(report.errors.iter().any(|e| e.message.contains("red")));
    }

    #[test]
    fn custom_can_extend_custom_and_duplicates_are_rejected() {
        let dir = TempDir::new("chain");
        write(
            &dir,
            "a.json",
            r##"{"id":"a","palette":{"accent":"#010203"}}"##,
        );
        write(&dir, "b.json", r#"{"id":"b","extends":"a"}"#);
        write(&dir, "c.json", r#"{"id":"a"}"#);
        let mut registry = ThemeRegistry::builtin();
        let report = ThemeLoader::new(&dir.0).load(&registry);
        assert_eq!(report.themes.len(), 2);
        assert_eq!(report.themes[1].palette, report.themes[0].palette);
        assert_eq!(report.errors.len(), 1);
        registry.set_custom(report);
        assert!(registry.contains("b"));
        assert_eq!(registry.errors().len(), 1);
    }

    #[test]
    fn missing_directory_loads_nothing() {
        let loader = ThemeLoader::new(std::env::temp_dir().join("uplink-theme-does-not-exist"));
        assert_eq!(
            loader.load(&ThemeRegistry::builtin()),
            LoadReport::default()
        );
    }

    #[test]
    fn new_file_produces_a_reload_message() {
        let dir = TempDir::new("watch");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _watcher = ThemeWatcher::start(&dir.0, tx).unwrap();
        write(&dir, "fresh.json", r#"{"id":"fresh"}"#);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut got = None;
        while Instant::now() < deadline {
            if let Ok(msg) = rx.try_recv() {
                got = Some(msg);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let msg = got.expect("no reload message");
        assert!(msg.paths.iter().any(|p| p.ends_with("fresh.json")));
    }
}
