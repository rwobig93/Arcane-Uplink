//! Reading, writing, importing and deleting custom theme files in the themes directory.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::draft::{unique_id, ParentIndex};
use crate::theme::{ThemeLoader, ThemeRegistry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub id: String,
    /// The display name of the stored theme.
    pub name: String,
    pub path: PathBuf,
    /// The id the file carried when it clashed with an existing theme.
    pub renamed_from: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ThemeStore {
    dir: PathBuf,
}

impl ThemeStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn for_app() -> Option<Self> {
        ThemeLoader::for_app().map(|loader| Self::new(loader.dir()))
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// The file that defines custom theme `id`, wherever it is named.
    fn find(&self, id: &str) -> Option<(PathBuf, Value)> {
        ThemeLoader::new(&self.dir)
            .read()
            .into_iter()
            .find_map(|file| {
                let content = file.content.ok()?;
                (content.get("id").and_then(Value::as_str) == Some(id))
                    .then_some((file.path, content))
            })
    }

    pub fn read_raw(&self, id: &str) -> Option<Value> {
        self.find(id).map(|(_, raw)| raw)
    }

    /// Writes `raw` through a temporary file so a reader never sees half a theme. An existing
    /// file for the same id is replaced in place, whatever it is called.
    pub fn save(&self, raw: &Value) -> std::io::Result<PathBuf> {
        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| std::io::Error::other("theme has no id"))?;
        std::fs::create_dir_all(&self.dir)?;
        let target = self
            .find(id)
            .map_or_else(|| self.path_for(id), |(path, _)| path);
        let temp = target.with_extension("json.tmp");
        std::fs::write(&temp, to_pretty(raw))?;
        if let Err(err) = std::fs::rename(&temp, &target) {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        Ok(target)
    }

    pub fn delete(&self, id: &str) -> std::io::Result<()> {
        match self.find(id) {
            Some((path, _)) => std::fs::remove_file(path),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "That theme file was not found.",
            )),
        }
    }

    /// Validates the theme file at `source` against `registry` and copies it into the themes
    /// directory, renaming its id when a theme with that id already exists.
    pub fn import(&self, source: &Path, registry: &ThemeRegistry) -> Result<Imported, String> {
        let text = std::fs::read_to_string(source).map_err(|e| {
            tracing::warn!(error = %e, "theme file could not be read");
            "Could not read that theme file.".to_owned()
        })?;
        let mut raw: Value = serde_json::from_str(&text).map_err(|e| {
            tracing::warn!(error = %e, "theme file is not valid JSON");
            NOT_A_THEME.to_owned()
        })?;
        if !raw.is_object() {
            return Err(NOT_A_THEME.into());
        }
        let parents = ParentIndex::from_registry(registry);
        let spec = parents
            .resolve(&raw)
            .map_err(|e| {
                tracing::warn!(error = %e, "theme file is not valid");
                "This theme file is not valid. Check the file and try again.".to_owned()
            })?
            .spec;
        let original = spec.id.clone();
        let taken = |id: &str| registry.contains(id) || self.find(id).is_some();
        let mut renamed_from = None;
        if taken(&original) {
            let id = unique_id(&original, &taken);
            raw["id"] = json!(id);
            if let Some(name) = raw.get("name").and_then(Value::as_str) {
                raw["name"] = json!(format!("{name} (imported)"));
            }
            renamed_from = Some(original);
        }
        let id = raw["id"].as_str().unwrap_or_default().to_owned();
        let name = raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_owned();
        let path = self.save(&raw).map_err(|e| {
            tracing::warn!(error = %e, "imported theme could not be stored");
            "Could not save the imported theme. Check the themes folder and try again.".to_owned()
        })?;
        Ok(Imported {
            id,
            name,
            path,
            renamed_from,
        })
    }
}

const NOT_A_THEME: &str = "This file is not a theme.";

/// Pretty JSON with a trailing newline.
pub fn to_pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::appearance::draft::ThemeDraft;
    use crate::features::settings::appearance::roles::Role;
    use crate::theme::color::{parse_hex, to_hex};

    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "uplink-appearance-{tag}-{}-{}",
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

    #[test]
    fn save_then_reload_keeps_the_edits() {
        let dir = TempDir::new("save");
        let store = ThemeStore::new(&dir.0);
        let registry = ThemeRegistry::builtin();
        let mut draft = ThemeDraft::duplicate(registry.get("glass"), &|_| false);
        draft.set_color(Role::Accent, parse_hex("#12ab34").unwrap());
        draft.set_intensity(1.5);
        draft.set_tint_alpha(0.25);
        draft.set_name("Mine");
        store.save(&draft.raw()).unwrap();

        let mut reloaded = ThemeRegistry::builtin();
        let report = ThemeLoader::new(&dir.0).load(&reloaded);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        reloaded.set_custom(report);
        let spec = reloaded.get(draft.id());
        assert_eq!(spec.name, "Mine");
        assert_eq!(to_hex(spec.palette.accent), "#12ab34");
        assert_eq!(spec.effects.intensity, 1.5);
        assert_eq!(spec.glass.tint_alpha, 0.25);
        assert_eq!(spec.palette.base, registry.get("glass").palette.base);
        assert_eq!(store.read_raw(draft.id()).unwrap(), draft.raw());
    }

    #[test]
    fn saving_twice_replaces_the_same_file() {
        let dir = TempDir::new("resave");
        let store = ThemeStore::new(&dir.0);
        let mut draft = ThemeDraft::duplicate(ThemeRegistry::builtin().get("glass"), &|_| false);
        let first = store.save(&draft.raw()).unwrap();
        draft.set_name("Renamed");
        assert_eq!(store.save(&draft.raw()).unwrap(), first);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn import_renames_on_id_clash() {
        let dir = TempDir::new("import");
        let store = ThemeStore::new(dir.0.join("themes"));
        let incoming = dir.0.join("incoming.json");
        std::fs::write(
            &incoming,
            r##"{"id":"glass","name":"Mine","extends":"tron","palette":{"accent":"#010203"}}"##,
        )
        .unwrap();
        let registry = ThemeRegistry::builtin();

        let first = store.import(&incoming, &registry).unwrap();
        assert_eq!(first.id, "glass-2");
        assert_eq!(first.renamed_from.as_deref(), Some("glass"));
        assert_eq!(
            store.read_raw("glass-2").unwrap()["name"],
            "Mine (imported)"
        );

        let mut registry = registry;
        registry.set_custom(ThemeLoader::new(dir.0.join("themes")).load(&registry));
        assert!(registry.contains("glass-2"));
        let second = store.import(&incoming, &registry).unwrap();
        assert_eq!(second.id, "glass-3");

        std::fs::write(&incoming, r#"{"id":"fresh"}"#).unwrap();
        let third = store.import(&incoming, &registry).unwrap();
        assert_eq!((third.id.as_str(), third.renamed_from), ("fresh", None));
    }

    #[test]
    fn import_rejects_invalid_files() {
        let dir = TempDir::new("reject");
        let store = ThemeStore::new(dir.0.join("themes"));
        let registry = ThemeRegistry::builtin();
        for (name, body) in [
            ("garbage.json", "{ nope"),
            ("array.json", "[]"),
            ("colour.json", r#"{"id":"x","palette":{"accent":"red"}}"#),
            ("parent.json", r#"{"id":"x","extends":"missing"}"#),
            ("noid.json", r#"{"name":"x"}"#),
        ] {
            let path = dir.0.join(name);
            std::fs::write(&path, body).unwrap();
            assert!(store.import(&path, &registry).is_err(), "{name}");
        }
        assert!(!dir.0.join("themes").exists());
    }

    #[test]
    fn delete_removes_the_file() {
        let dir = TempDir::new("delete");
        let store = ThemeStore::new(&dir.0);
        let draft = ThemeDraft::duplicate(ThemeRegistry::builtin().get("glass"), &|_| false);
        store.save(&draft.raw()).unwrap();
        store.delete(draft.id()).unwrap();
        assert!(store.read_raw(draft.id()).is_none());
        assert!(store.delete(draft.id()).is_err());
    }
}
