//! Theme data model. A theme is pure data; partial files inherit from a parent via `extends`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use super::palette::Palette;

/// Parent chains deeper than this are treated as cycles.
const MAX_EXTENDS_DEPTH: usize = 8;

/// Ambient scene identifiers the effects layer can render. Custom themes may only pick from
/// this list; anything else falls back to no scene.
pub const KNOWN_SCENES: &[&str] = &[
    "aurora",
    "bokeh",
    "code_rain",
    "grid",
    "bubbles",
    "runes",
    "embers",
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ThemeError {
    #[error("invalid theme: {0}")]
    Invalid(String),
    #[error("theme has no `id`")]
    MissingId,
    #[error("theme id `{0}` is not valid (use lowercase letters, digits, `-` and `_`)")]
    BadId(String),
    #[error("theme id `{0}` is a builtin and cannot be replaced")]
    ShadowsBuiltin(String),
    #[error("theme id `{0}` is defined more than once")]
    Duplicate(String),
    #[error("theme extends unknown theme `{0}`")]
    UnknownParent(String),
    #[error("theme `extends` chain is cyclic or deeper than {MAX_EXTENDS_DEPTH}")]
    ExtendsCycle,
    #[error("{0}")]
    Io(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SceneId(pub String);

impl SceneId {
    pub fn none() -> Self {
        Self(String::new())
    }

    pub fn is_none(&self) -> bool {
        self.0.is_empty()
    }

    pub fn is_known(&self) -> bool {
        KNOWN_SCENES.contains(&self.0.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Typography {
    /// Body and UI family.
    pub family: String,
    /// Monospace family for numeric readouts.
    pub mono: String,
    /// Heading family.
    pub display: String,
    /// Multiplier applied to the shared type scale.
    pub scale: f32,
}

impl Default for Typography {
    fn default() -> Self {
        Self {
            family: "Inter".into(),
            mono: "JetBrains Mono".into(),
            display: "Orbitron".into(),
            scale: 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub scene: SceneId,
    /// Scene-specific numeric parameters (density, speed, ...).
    pub params: BTreeMap<String, f64>,
    /// Ambient glow and bloom multiplier; 0 disables glow.
    pub intensity: f32,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            scene: SceneId::none(),
            params: BTreeMap::new(),
            intensity: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlassMaterial {
    Mica,
    #[default]
    Acrylic,
    Blur,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Glass {
    pub enabled: bool,
    pub material: GlassMaterial,
    /// Alpha of the surface tint drawn over the blurred backdrop.
    pub tint_alpha: f32,
}

impl Default for Glass {
    fn default() -> Self {
        Self {
            enabled: false,
            material: GlassMaterial::default(),
            tint_alpha: 0.6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionOverrides {
    /// Length of the cross-fade when switching to this theme.
    pub transition_ms: u32,
    /// Multiplier for ambient and UI animation pace.
    pub speed: f32,
}

impl Default for MotionOverrides {
    fn default() -> Self {
        Self {
            transition_ms: 350,
            speed: 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeSpec {
    pub id: String,
    pub name: String,
    pub extends: Option<String>,
    pub palette: Palette,
    pub typography: Typography,
    pub effects: Effects,
    pub glass: Glass,
    pub motion: MotionOverrides,
}

/// A fully merged theme plus non-fatal findings.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTheme {
    pub spec: ThemeSpec,
    pub warnings: Vec<String>,
}

pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Recursive object merge; non-object values in `over` replace those in `base`.
pub fn merge_json(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(key) {
                    Some(slot) => merge_json(slot, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (slot, over) => *slot = over.clone(),
    }
}

impl ThemeSpec {
    /// Merges `raw` over its `extends` chain (looked up through `lookup`) and deserializes it.
    pub fn resolve<'a>(
        raw: &Value,
        lookup: &dyn Fn(&str) -> Option<&'a Value>,
    ) -> Result<ResolvedTheme, ThemeError> {
        let merged = Self::merged(raw, lookup, 0)?;
        let mut spec: ThemeSpec =
            serde_json::from_value(merged).map_err(|e| ThemeError::Invalid(e.to_string()))?;
        spec.extends = raw
            .get("extends")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if spec.id.is_empty() {
            return Err(ThemeError::MissingId);
        }
        if !is_valid_id(&spec.id) {
            return Err(ThemeError::BadId(spec.id));
        }
        if spec.name.trim().is_empty() {
            spec.name = spec.id.clone();
        }
        let mut warnings = Vec::new();
        if !spec.effects.scene.is_none() && !spec.effects.scene.is_known() {
            warnings.push(format!(
                "unknown scene `{}` replaced with none",
                spec.effects.scene.0
            ));
            spec.effects.scene = SceneId::none();
        }
        spec.effects.intensity = spec.effects.intensity.clamp(0.0, 2.0);
        spec.glass.tint_alpha = spec.glass.tint_alpha.clamp(0.0, 1.0);
        spec.typography.scale = spec.typography.scale.clamp(0.5, 2.0);
        spec.motion.speed = spec.motion.speed.clamp(0.0, 4.0);
        Ok(ResolvedTheme { spec, warnings })
    }

    fn merged<'a>(
        raw: &Value,
        lookup: &dyn Fn(&str) -> Option<&'a Value>,
        depth: usize,
    ) -> Result<Value, ThemeError> {
        if depth > MAX_EXTENDS_DEPTH {
            return Err(ThemeError::ExtendsCycle);
        }
        let Some(parent_id) = raw.get("extends").and_then(Value::as_str) else {
            return Ok(raw.clone());
        };
        let parent =
            lookup(parent_id).ok_or_else(|| ThemeError::UnknownParent(parent_id.into()))?;
        let mut base = Self::merged(parent, lookup, depth + 1)?;
        merge_json(&mut base, raw);
        Ok(base)
    }
}

#[cfg(test)]
mod tests {
    use super::super::color::to_hex;
    use super::*;
    use serde_json::json;

    fn no_lookup(_: &str) -> Option<&'static Value> {
        None
    }

    #[test]
    fn extends_merges_partial_overrides() {
        let parent = json!({"id": "p", "name": "P",
            "palette": {"accent": "#112233", "base": "#000000"},
            "effects": {"scene": "grid", "intensity": 0.5}});
        let child = json!({"id": "c", "extends": "p", "palette": {"accent": "#aabbcc"}});
        let lookup = |id: &str| (id == "p").then_some(&parent);
        let r = ThemeSpec::resolve(&child, &lookup).unwrap();
        assert_eq!(r.spec.id, "c");
        assert_eq!(to_hex(r.spec.palette.accent), "#aabbcc");
        assert_eq!(to_hex(r.spec.palette.base), "#000000");
        assert_eq!(r.spec.effects.scene.0, "grid");
        assert_eq!(r.spec.effects.intensity, 0.5);
    }

    #[test]
    fn bad_colour_is_an_error_not_a_panic() {
        let raw = json!({"id": "x", "palette": {"accent": "nope"}});
        let err = ThemeSpec::resolve(&raw, &no_lookup).unwrap_err();
        assert!(matches!(err, ThemeError::Invalid(m) if m.contains("nope")));
    }

    #[test]
    fn unknown_scene_becomes_none_with_warning() {
        let raw = json!({"id": "x", "effects": {"scene": "fireworks"}});
        let r = ThemeSpec::resolve(&raw, &no_lookup).unwrap();
        assert!(r.spec.effects.scene.is_none());
        assert_eq!(r.warnings.len(), 1);
    }

    #[test]
    fn cycles_and_missing_parents_fail() {
        let a = json!({"id": "a", "extends": "b"});
        let b = json!({"id": "b", "extends": "a"});
        let lookup = |id: &str| match id {
            "a" => Some(&a),
            "b" => Some(&b),
            _ => None,
        };
        assert_eq!(
            ThemeSpec::resolve(&a, &lookup).unwrap_err(),
            ThemeError::ExtendsCycle
        );
        let orphan = json!({"id": "o", "extends": "zzz"});
        assert_eq!(
            ThemeSpec::resolve(&orphan, &lookup).unwrap_err(),
            ThemeError::UnknownParent("zzz".into())
        );
    }

    #[test]
    fn rejects_bad_ids() {
        let raw = json!({"id": "Bad Id"});
        assert!(matches!(
            ThemeSpec::resolve(&raw, &no_lookup).unwrap_err(),
            ThemeError::BadId(_)
        ));
    }
}
