//! Builtin theme set plus the user's custom themes.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

use super::loader::LoadReport;
use super::spec::{ThemeError, ThemeSpec};

pub const DEFAULT_THEME_ID: &str = "glass";

/// Builtin sources in display order. Each file is replaced wholesale by its theme item.
const BUILTIN_SOURCES: &[(&str, &str)] = &[
    ("glass", include_str!("../../assets/themes/glass.json")),
    ("hacker", include_str!("../../assets/themes/hacker.json")),
    ("tron", include_str!("../../assets/themes/tron.json")),
    (
        "bubblegum",
        include_str!("../../assets/themes/bubblegum.json"),
    ),
    ("arcane", include_str!("../../assets/themes/arcane.json")),
    ("haze", include_str!("../../assets/themes/haze.json")),
    (
        "dragonfire",
        include_str!("../../assets/themes/dragonfire.json"),
    ),
];

/// A problem found while loading a custom theme, shown in the appearance settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeIssue {
    pub file: Option<PathBuf>,
    pub message: String,
}

impl ThemeIssue {
    pub fn new(file: Option<PathBuf>, error: &ThemeError) -> Self {
        Self {
            file,
            message: error.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ThemeRegistry {
    builtin_raw: BTreeMap<String, Value>,
    builtin: Vec<ThemeSpec>,
    custom: Vec<ThemeSpec>,
    errors: Vec<ThemeIssue>,
    warnings: Vec<ThemeIssue>,
}

impl Default for ThemeRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ThemeRegistry {
    pub fn builtin() -> Self {
        let mut builtin_raw = BTreeMap::new();
        for (id, source) in BUILTIN_SOURCES {
            if let Ok(value) = serde_json::from_str::<Value>(source) {
                builtin_raw.insert((*id).to_owned(), value);
            }
        }
        let lookup = |id: &str| builtin_raw.get(id);
        let mut builtin = Vec::new();
        for (id, _) in BUILTIN_SOURCES {
            let resolved = builtin_raw
                .get(*id)
                .and_then(|raw| ThemeSpec::resolve(raw, &lookup).ok());
            if let Some(resolved) = resolved {
                builtin.push(resolved.spec);
            }
        }
        if builtin.is_empty() {
            builtin.push(ThemeSpec {
                id: DEFAULT_THEME_ID.into(),
                name: "Glass".into(),
                ..ThemeSpec::default()
            });
        }
        Self {
            builtin_raw,
            builtin,
            custom: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub fn is_builtin(&self, id: &str) -> bool {
        self.builtin.iter().any(|t| t.id == id)
    }

    pub fn builtin_raw(&self, id: &str) -> Option<&Value> {
        self.builtin_raw.get(id)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.find(id).is_some()
    }

    fn find(&self, id: &str) -> Option<&ThemeSpec> {
        self.builtin
            .iter()
            .chain(self.custom.iter())
            .find(|t| t.id == id)
    }

    /// Theme for `id`, or Glass when the id is unknown.
    pub fn get(&self, id: &str) -> &ThemeSpec {
        self.find(id)
            .or_else(|| self.find(DEFAULT_THEME_ID))
            .unwrap_or(&self.builtin[0])
    }

    /// Builtins first, then custom themes in load order.
    pub fn all(&self) -> impl Iterator<Item = &ThemeSpec> {
        self.builtin.iter().chain(self.custom.iter())
    }

    pub fn custom(&self) -> &[ThemeSpec] {
        &self.custom
    }

    pub fn errors(&self) -> &[ThemeIssue] {
        &self.errors
    }

    pub fn warnings(&self) -> &[ThemeIssue] {
        &self.warnings
    }

    /// Replaces the custom set with the outcome of a directory load.
    pub fn set_custom(&mut self, report: LoadReport) {
        self.custom = report.themes;
        self.errors = report.errors;
        self.warnings = report.warnings;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ships_exactly_the_seven_builtins() {
        let reg = ThemeRegistry::builtin();
        let ids: Vec<_> = reg.all().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "glass",
                "hacker",
                "tron",
                "bubblegum",
                "arcane",
                "haze",
                "dragonfire"
            ]
        );
    }

    #[test]
    fn every_builtin_resolves_and_differs_from_glass() {
        let reg = ThemeRegistry::builtin();
        let glass = reg.get("glass").palette;
        for id in [
            "hacker",
            "tron",
            "bubblegum",
            "arcane",
            "haze",
            "dragonfire",
        ] {
            let theme = reg.get(id);
            assert_eq!(theme.id, id);
            assert_ne!(
                theme.palette, glass,
                "{id} should not reuse the glass palette"
            );
        }
        assert_eq!(reg.get("hacker").name, "Hacker");
    }

    #[test]
    fn unknown_id_falls_back_to_glass() {
        let reg = ThemeRegistry::builtin();
        assert_eq!(reg.get("nope").id, "glass");
        assert!(!reg.contains("nope"));
    }
}
