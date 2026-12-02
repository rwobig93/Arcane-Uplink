//! A custom theme being edited. Only what the user changed is kept, on top of an `extends`
//! parent, so the saved file stays minimal.

use std::collections::BTreeMap;

use iced::Color;
use serde_json::{json, Map, Value};

use super::roles::Role;
use crate::theme::color::to_hex;
use crate::theme::spec::{is_valid_id, ResolvedTheme, ThemeError};
use crate::theme::{LoadReport, ThemeRegistry, ThemeSpec};

const MAX_ID_LEN: usize = 48;

/// Every known theme as plain JSON with `extends` already folded in, so a draft or an imported
/// file can name any of them as its parent.
#[derive(Debug, Clone, Default)]
pub struct ParentIndex(BTreeMap<String, Value>);

impl ParentIndex {
    pub fn from_registry(registry: &ThemeRegistry) -> Self {
        Self(
            registry
                .all()
                .map(|spec| (spec.id.clone(), Self::flatten(spec)))
                .collect(),
        )
    }

    /// The full spec as a standalone theme file (no `extends`).
    pub fn flatten(spec: &ThemeSpec) -> Value {
        let mut value = serde_json::to_value(spec).unwrap_or_else(|_| json!({}));
        if let Some(object) = value.as_object_mut() {
            object.remove("extends");
        }
        value
    }

    pub fn resolve(&self, raw: &Value) -> Result<ResolvedTheme, ThemeError> {
        ThemeSpec::resolve(raw, &|id| self.0.get(id))
    }
}

/// `base`, or `base-2`, `base-3`, ... until `taken` stops matching.
pub fn unique_id(base: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let base: String = base.chars().take(MAX_ID_LEN - 4).collect();
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or(base)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeDraft {
    raw: Map<String, Value>,
}

impl ThemeDraft {
    pub fn from_raw(raw: Value) -> Option<Self> {
        let Value::Object(raw) = raw else { return None };
        let id = raw.get("id").and_then(Value::as_str)?;
        is_valid_id(id).then_some(Self { raw })
    }

    /// A new theme named `<source name> (custom)` that inherits everything from `source`.
    pub fn duplicate(source: &ThemeSpec, taken: &dyn Fn(&str) -> bool) -> Self {
        let id = unique_id(&format!("{}-custom", source.id), taken);
        let mut raw = Map::new();
        raw.insert("id".into(), json!(id));
        raw.insert("name".into(), json!(format!("{} (custom)", source.name)));
        raw.insert("extends".into(), json!(source.id));
        Self { raw }
    }

    pub fn raw(&self) -> Value {
        Value::Object(self.raw.clone())
    }

    pub fn id(&self) -> &str {
        self.raw.get("id").and_then(Value::as_str).unwrap_or("")
    }

    pub fn name(&self) -> &str {
        self.raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_else(|| self.id())
    }

    pub fn set_name(&mut self, name: &str) {
        self.raw.insert("name".into(), json!(name));
    }

    pub fn set_color(&mut self, role: Role, color: Color) {
        self.section("palette")
            .insert(role.key().into(), json!(to_hex(color)));
    }

    pub fn set_intensity(&mut self, intensity: f32) {
        self.section("effects")
            .insert("intensity".into(), json!(round2(intensity)));
    }

    pub fn set_tint_alpha(&mut self, alpha: f32) {
        self.section("glass")
            .insert("tint_alpha".into(), json!(round2(alpha)));
    }

    fn section(&mut self, key: &str) -> &mut Map<String, Value> {
        let slot = self
            .raw
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        match slot {
            Value::Object(map) => map,
            _ => unreachable!("section was just made an object"),
        }
    }

    pub fn resolve(&self, parents: &ParentIndex) -> Result<ThemeSpec, ThemeError> {
        parents.resolve(&self.raw()).map(|r| r.spec)
    }
}

fn round2(value: f32) -> f64 {
    (f64::from(value) * 100.0).round() / 100.0
}

/// `base` with the custom theme `spec` added or replaced, as if it had been loaded from disk.
pub fn with_custom(base: &ThemeRegistry, spec: ThemeSpec) -> ThemeRegistry {
    let mut themes = base.custom().to_vec();
    match themes.iter_mut().find(|t| t.id == spec.id) {
        Some(slot) => *slot = spec,
        None => themes.push(spec),
    }
    rebuilt(base, themes)
}

/// `base` without the custom theme `id`.
pub fn without_custom(base: &ThemeRegistry, id: &str) -> ThemeRegistry {
    let themes = base
        .custom()
        .iter()
        .filter(|t| t.id != id)
        .cloned()
        .collect();
    rebuilt(base, themes)
}

fn rebuilt(base: &ThemeRegistry, themes: Vec<ThemeSpec>) -> ThemeRegistry {
    let mut registry = base.clone();
    registry.set_custom(LoadReport {
        themes,
        errors: base.errors().to_vec(),
        warnings: base.warnings().to_vec(),
    });
    registry
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::parse_hex;

    fn glass() -> (ThemeRegistry, ParentIndex) {
        let registry = ThemeRegistry::builtin();
        let index = ParentIndex::from_registry(&registry);
        (registry, index)
    }

    #[test]
    fn duplicate_is_a_minimal_extends_spec() {
        let (registry, index) = glass();
        let draft = ThemeDraft::duplicate(registry.get("glass"), &|id| registry.contains(id));
        let raw = draft.raw();
        let mut keys: Vec<&str> = raw
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["extends", "id", "name"]);
        assert_eq!(raw["extends"], "glass");
        assert_eq!(raw["name"], "Glass (custom)");
        let spec = draft.resolve(&index).unwrap();
        assert_eq!(spec.palette, registry.get("glass").palette);
        assert_eq!(spec.extends.as_deref(), Some("glass"));
    }

    #[test]
    fn edits_store_only_the_changed_keys() {
        let (registry, index) = glass();
        let mut draft = ThemeDraft::duplicate(registry.get("tron"), &|_| false);
        draft.set_color(Role::Accent, parse_hex("#ff00ff").unwrap());
        draft.set_intensity(0.333);
        let raw = draft.raw();
        assert_eq!(raw["palette"].as_object().unwrap().len(), 1);
        assert_eq!(raw["palette"]["accent"], "#ff00ff");
        assert_eq!(raw["effects"]["intensity"], 0.33);
        assert!(raw.get("glass").is_none());
        let spec = draft.resolve(&index).unwrap();
        assert_eq!(to_hex(spec.palette.accent), "#ff00ff");
        assert_eq!(spec.palette.base, registry.get("tron").palette.base);
    }

    #[test]
    fn ids_are_made_unique() {
        let taken = |id: &str| id == "a" || id == "a-2";
        assert_eq!(unique_id("a", &taken), "a-3");
        assert_eq!(unique_id("b", &taken), "b");
        let long = "x".repeat(80);
        assert!(is_valid_id(&unique_id(&long, &|_| false)));
    }

    #[test]
    fn preview_registry_replaces_and_removes() {
        let (registry, index) = glass();
        let mut draft = ThemeDraft::duplicate(registry.get("glass"), &|_| false);
        let first = with_custom(&registry, draft.resolve(&index).unwrap());
        assert!(first.contains(draft.id()));
        draft.set_color(Role::Accent, parse_hex("#010203").unwrap());
        let second = with_custom(&first, draft.resolve(&index).unwrap());
        assert_eq!(second.custom().len(), 1);
        assert_eq!(to_hex(second.get(draft.id()).palette.accent), "#010203");
        assert!(!without_custom(&second, draft.id()).contains(draft.id()));
    }
}
