//! The ambient scene contract and the registry mapping scene ids to implementations.

use std::collections::BTreeMap;
use std::rc::Rc;

use iced::widget::canvas::Frame;
use iced::Color;

use super::tier::Quality;
use crate::theme::spec::SceneId;
use crate::theme::Palette;

/// Scene time wraps after this many seconds to keep `f32` precision. Periodic
/// motion whose period divides this value loops without a visible jump.
pub const SCENE_TIME_WRAP: f64 = 3600.0;

/// A full-window animated backdrop drawn under the main window content.
///
/// Implementations are stateless or precompute their geometry at construction;
/// the host owns caching, timing, cross-fades and pausing.
pub trait AmbientScene {
    /// Registry key; builtin ids are listed in `theme::spec::KNOWN_SCENES`.
    fn id(&self) -> &'static str;

    /// False for scenes that look the same at every `t`; the host then never
    /// schedules frames for them.
    fn animated(&self) -> bool {
        true
    }

    /// Scene-time multiplier that makes the Default background speed look right
    /// for this scene.
    fn pace(&self) -> f32 {
        1.0
    }

    /// Draws the scene at `t` seconds of scene time (theme speed applied,
    /// wrapped at [`SCENE_TIME_WRAP`]). Colours must pass through
    /// [`SceneParams::fade`] so cross-fades work.
    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams);

    /// True when the scene splits out geometry that does not change between
    /// frames. The host then caches [`Self::draw_static`] and calls [`Self::draw`]
    /// for the animated part only, painted over the cached layer.
    fn has_static_layer(&self) -> bool {
        false
    }

    /// The time-independent geometry of a scene with a static layer.
    fn draw_static(&self, _frame: &mut Frame, _palette: &Palette, _params: &SceneParams) {}

    /// The single frame shown when motion is reduced, effects are off or the
    /// scene is paused. Must be cheap: it is re-rendered with every window redraw.
    fn static_frame(&self, frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        self.draw(frame, 0.0, palette, params);
    }
}

/// Theme-supplied tuning plus the host's per-draw opacity and quality.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneParams {
    values: Rc<BTreeMap<String, f64>>,
    /// Theme glow multiplier in 0..=2; 0 means no glow.
    pub intensity: f32,
    /// Layer opacity in 0..=1 during a cross-fade, otherwise 1.
    pub opacity: f32,
    pub quality: Quality,
}

impl Default for SceneParams {
    fn default() -> Self {
        Self::new(BTreeMap::new(), 1.0)
    }
}

impl SceneParams {
    pub fn new(values: BTreeMap<String, f64>, intensity: f32) -> Self {
        Self {
            values: Rc::new(values),
            intensity,
            opacity: 1.0,
            quality: Quality::High,
        }
    }

    /// The named theme parameter, or `default` when missing or not finite.
    pub fn get(&self, key: &str, default: f32) -> f32 {
        self.values
            .get(key)
            .map(|v| *v as f32)
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }

    /// Like [`Self::get`], clamped to `min..=max`.
    pub fn get_clamped(&self, key: &str, default: f32, min: f32, max: f32) -> f32 {
        self.get(key, default).clamp(min, max)
    }

    pub fn values(&self) -> &BTreeMap<String, f64> {
        &self.values
    }

    /// `color` with its alpha scaled by the layer opacity.
    pub fn fade(&self, color: Color) -> Color {
        Color {
            a: color.a * self.opacity,
            ..color
        }
    }

    pub fn with_opacity(&self, opacity: f32) -> Self {
        Self {
            opacity: opacity.clamp(0.0, 1.0),
            ..self.clone()
        }
    }

    pub fn with_quality(&self, quality: Quality) -> Self {
        Self {
            quality,
            ..self.clone()
        }
    }
}

/// Scene implementations by id.
#[derive(Clone, Default)]
pub struct SceneRegistry {
    scenes: BTreeMap<&'static str, Rc<dyn AmbientScene>>,
}

impl std::fmt::Debug for SceneRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.scenes.keys()).finish()
    }
}

impl SceneRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Every theme scene plus the diagnostic [`super::debug::DebugScene`].
    pub fn builtin() -> Self {
        let mut registry = Self::empty();
        super::scenes::register_builtin(&mut registry);
        registry.register_default::<super::debug::DebugScene>();
        registry
    }

    /// Adds `scene`, replacing any scene with the same id.
    pub fn register(&mut self, scene: impl AmbientScene + 'static) {
        self.scenes.insert(scene.id(), Rc::new(scene));
    }

    /// Adds the default-constructed `S`.
    pub fn register_default<S: AmbientScene + Default + 'static>(&mut self) {
        self.register(S::default());
    }

    pub fn get(&self, id: &SceneId) -> Option<Rc<dyn AmbientScene>> {
        self.scenes.get(id.0.as_str()).cloned()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.scenes.contains_key(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.scenes.keys().copied()
    }
}

/// Draws nothing and never animates; for tests and as an explicit blank scene.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullScene;

impl NullScene {
    pub const ID: &'static str = "null";
}

impl AmbientScene for NullScene {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn animated(&self) -> bool {
        false
    }

    fn draw(&self, _frame: &mut Frame, _t: f32, _palette: &Palette, _params: &SceneParams) {}
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::theme::spec::KNOWN_SCENES;

    #[test]
    fn every_theme_scene_id_is_registered_and_only_debug_is_extra() {
        let registry = SceneRegistry::builtin();
        let registered: BTreeSet<&str> = registry.ids().collect();
        let known: BTreeSet<&str> = KNOWN_SCENES.iter().copied().collect();
        assert!(known.is_subset(&registered), "{known:?} vs {registered:?}");
        let extra: Vec<&str> = registered.difference(&known).copied().collect();
        assert_eq!(extra, [super::super::debug::DebugScene::ID]);
    }

    #[test]
    fn lookup_by_scene_id() {
        let mut registry = SceneRegistry::empty();
        registry.register(NullScene);
        assert!(registry.get(&SceneId(NullScene::ID.into())).is_some());
        assert!(registry.get(&SceneId("missing".into())).is_none());
        assert!(registry.get(&SceneId::none()).is_none());
    }

    #[test]
    fn params_read_defaults_and_fade_alpha() {
        let mut values = BTreeMap::new();
        values.insert("density".to_owned(), 0.25);
        values.insert("bad".to_owned(), f64::NAN);
        let params = SceneParams::new(values, 1.0).with_opacity(0.5);
        assert_eq!(params.get("density", 1.0), 0.25);
        assert_eq!(params.get("bad", 2.0), 2.0);
        assert_eq!(params.get("missing", 3.0), 3.0);
        assert_eq!(params.get_clamped("density", 1.0, 0.5, 1.0), 0.5);
        let faded = params.fade(Color::from_rgba(1.0, 0.0, 0.0, 0.8));
        assert!((faded.a - 0.4).abs() < 1e-6);
        assert_eq!(faded.r, 1.0);
    }
}
