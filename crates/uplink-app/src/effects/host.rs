//! The ambient scene layer drawn under the main window content.
//!
//! Scene frames are not driven by app messages. The scene canvas schedules its
//! own redraws with `RedrawRequest::At`, so an animated scene redraws only the
//! main window and never rebuilds the view or wakes widget windows. The host
//! decides whether the canvas may schedule at all ([`EffectsHost::tick_interval`])
//! and at which rate; with no interval the scene shows its static frame and the
//! app idles with no timers.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use iced::widget::canvas::{self, Action, Event, Geometry};
use iced::widget::space;
use iced::{
    event, mouse, window, Element, Length, Rectangle, Renderer, Size, Subscription, Task, Theme,
};

use super::scene::{AmbientScene, SceneParams, SceneRegistry, SCENE_TIME_WRAP};
use super::tier::{FrameMeter, Quality, TierPolicy};
use crate::config::{BackgroundSpeed, EffectsTier};
use crate::platform::renderer::{Backend, RendererInfo};
use crate::shell::ctx::{AppCtx, WindowSize};
use crate::theme::spec::{Effects, SceneId, ThemeSpec};
use crate::theme::Palette;

/// Diagnostic override for the active scene id, e.g. `debug`.
pub const SCENE_ENV: &str = "UPLINK_EFFECTS_SCENE";
/// Diagnostic override for the tier setting: `auto`, `off`, `low` or `high`.
pub const TIER_ENV: &str = "UPLINK_EFFECTS_TIER";

/// A redraw this close to the scheduled time counts as the scheduled frame.
const REDRAW_SLACK: Duration = Duration::from_millis(2);
/// A scene frame this long after the previous one, with frames scheduled the
/// whole time, means the UI thread stalled or the redraw chain was lost.
const LATE_FRAME: Duration = Duration::from_secs(2);

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// What the host needs from the app on every update.
#[derive(Debug, Clone, Copy)]
pub struct EffectsInputs<'a> {
    pub spec: &'a ThemeSpec,
    pub tier: EffectsTier,
    pub background_speed: BackgroundSpeed,
    pub reduced: bool,
    /// The main window is shown (not hidden to tray).
    pub visible: bool,
    /// The theme palette is mid cross-fade.
    pub palette_fading: bool,
    pub now: Instant,
    /// Where the host records the main window's size as it changes.
    pub window_size: Option<&'a WindowSize>,
}

impl<'a> EffectsInputs<'a> {
    pub fn from_ctx(ctx: &'a AppCtx) -> Self {
        Self {
            spec: ctx.theme.spec(),
            tier: ctx.ui.effects_tier,
            background_speed: ctx.ui.background_speed,
            reduced: ctx.clock.reduced(),
            visible: ctx.main_visible,
            palette_fading: ctx.theme.is_animating(ctx.clock.now()),
            now: ctx.clock.now(),
            window_size: Some(&ctx.window_size),
        }
    }
}

/// Developer overrides read from the environment at startup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DevOverrides {
    pub scene: Option<SceneId>,
    pub tier: Option<EffectsTier>,
}

impl DevOverrides {
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var(SCENE_ENV).ok().as_deref(),
            std::env::var(TIER_ENV).ok().as_deref(),
        )
    }

    pub fn parse(scene: Option<&str>, tier: Option<&str>) -> Self {
        let tier = tier.and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(EffectsTier::Auto),
            "off" => Some(EffectsTier::Off),
            "low" => Some(EffectsTier::Low),
            "high" => Some(EffectsTier::High),
            _ => None,
        });
        Self {
            scene: scene
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| SceneId(s.to_owned())),
            tier,
        }
    }
}

#[derive(Debug, Clone)]
pub enum EffectsMessage {
    Window(window::Id, WindowSignal),
    /// Reply to a minimised query sent when the host had seen the given number
    /// of size and focus signals.
    Minimized(window::Id, u64, Option<bool>),
    /// The canvas saw a cross-fade finish; the old scene can be dropped.
    FadeComplete,
}

/// The window events that reveal minimised state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowSignal {
    Resized(Size),
    Focused,
    Unfocused,
}

fn window_signal(
    event: iced::Event,
    _status: event::Status,
    id: window::Id,
) -> Option<EffectsMessage> {
    let iced::Event::Window(event) = event else {
        return None;
    };
    let signal = match event {
        window::Event::Resized(size) => WindowSignal::Resized(size),
        window::Event::Focused => WindowSignal::Focused,
        window::Event::Unfocused => WindowSignal::Unfocused,
        _ => return None,
    };
    Some(EffectsMessage::Window(id, signal))
}

/// Scene seconds that stay continuous when the theme speed changes.
#[derive(Debug, Clone, Copy)]
struct SceneClock {
    base: f64,
    since: Instant,
    speed: f64,
}

impl SceneClock {
    fn new(speed: f32, now: Instant) -> Self {
        Self {
            base: 0.0,
            since: now,
            speed: f64::from(speed),
        }
    }

    fn seconds(&self, at: Instant) -> f64 {
        self.base + at.saturating_duration_since(self.since).as_secs_f64() * self.speed
    }

    fn at(&self, at: Instant) -> f32 {
        (self.seconds(at) % SCENE_TIME_WRAP) as f32
    }

    fn set_speed(&mut self, speed: f32, now: Instant) {
        let speed = f64::from(speed);
        if speed != self.speed {
            self.base = self.seconds(now);
            self.since = now;
            self.speed = speed;
        }
    }
}

/// Everything that changes a layer's pixels; a new key clears its cache.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DrawKey {
    at: Option<Instant>,
    palette: Palette,
    opacity: f32,
    quality: Quality,
}

/// Everything besides the canvas size that changes a static layer's pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StaticKey {
    palette: Palette,
    opacity: f32,
    quality: Quality,
}

/// Cached geometry that does not depend on scene time. It is rebuilt only when
/// the canvas size or the [`StaticKey`] changes, or after [`Self::invalidate`].
struct StaticLayer {
    cache: canvas::Cache,
    drawn: Cell<Option<(Size, StaticKey)>>,
}

impl StaticLayer {
    fn new() -> Self {
        Self {
            cache: canvas::Cache::new(),
            drawn: Cell::new(None),
        }
    }

    fn invalidate(&self) {
        self.cache.clear();
        self.drawn.set(None);
    }

    /// Clears the cache when `size` or `key` differ from the last draw; true if it did.
    fn sync(&self, size: Size, key: StaticKey) -> bool {
        if self.drawn.get() == Some((size, key)) {
            return false;
        }
        self.cache.clear();
        self.drawn.set(Some((size, key)));
        true
    }
}

struct SceneLayer {
    id: SceneId,
    scene: Rc<dyn AmbientScene>,
    params: SceneParams,
    clock: SceneClock,
    cache: canvas::Cache,
    drawn: Cell<Option<DrawKey>>,
    static_layer: StaticLayer,
}

impl SceneLayer {
    fn new(
        id: SceneId,
        scene: Rc<dyn AmbientScene>,
        effects: &Effects,
        speed: f32,
        now: Instant,
    ) -> Self {
        Self {
            id,
            scene,
            params: SceneParams::new(effects.params.clone(), effects.intensity),
            clock: SceneClock::new(speed, now),
            cache: canvas::Cache::new(),
            drawn: Cell::new(None),
            static_layer: StaticLayer::new(),
        }
    }

    /// A theme speed of 0 freezes the scene, so it needs no frames either.
    fn animated(&self) -> bool {
        self.scene.animated() && self.clock.speed > 0.0
    }

    /// Applies edited theme parameters without restarting the scene.
    fn retune(&mut self, effects: &Effects, speed: f32, now: Instant) {
        if self.params.values() != &effects.params || self.params.intensity != effects.intensity {
            self.params = SceneParams::new(effects.params.clone(), effects.intensity);
            self.drawn.set(None);
            self.static_layer.invalidate();
        }
        self.clock.set_speed(speed, now);
    }

    fn draw(
        &self,
        renderer: &Renderer,
        size: Size,
        palette: Palette,
        at: Option<Instant>,
        opacity: f32,
        quality: Quality,
    ) -> Vec<Geometry> {
        let at = at.filter(|_| self.animated());
        let mut layers = Vec::with_capacity(2);
        // The static layer goes first so the animated one paints over it.
        if at.is_some() && self.scene.has_static_layer() {
            self.static_layer.sync(
                size,
                StaticKey {
                    palette,
                    opacity,
                    quality,
                },
            );
            layers.push(self.static_layer.cache.draw(renderer, size, |frame| {
                let mut params = self.params.clone();
                params.opacity = opacity;
                params.quality = quality;
                self.scene.draw_static(frame, &palette, &params);
            }));
        }
        let key = DrawKey {
            at,
            palette,
            opacity,
            quality,
        };
        if self.drawn.get() != Some(key) {
            self.cache.clear();
            self.drawn.set(Some(key));
        }
        layers.push(self.cache.draw(renderer, size, |frame| {
            let mut params = self.params.clone();
            params.opacity = opacity;
            params.quality = quality;
            match at {
                Some(at) => self.scene.draw(frame, self.clock.at(at), &palette, &params),
                None => self.scene.static_frame(frame, &palette, &params),
            }
        }));
        layers
    }
}

#[derive(Debug, Clone, Copy)]
struct Fade {
    started: Instant,
    duration: Duration,
    /// Opacity the outgoing layer had when the fade began.
    from_opacity: f32,
}

impl Fade {
    fn mix(&self, at: Instant) -> f32 {
        let elapsed = at.saturating_duration_since(self.started);
        smoothstep(elapsed.as_secs_f32() / self.duration.as_secs_f32())
    }

    fn is_done(&self, at: Instant) -> bool {
        at.saturating_duration_since(self.started) >= self.duration
    }
}

/// Per-canvas frame schedule, kept in the widget tree.
#[derive(Debug, Default)]
pub struct FrameState {
    frame: Option<Instant>,
    next_at: Option<Instant>,
    /// The host's run count when `frame` was drawn.
    run: u64,
}

/// The settings and window state that decide whether the scene may animate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PauseInputs {
    reduced: bool,
    hidden: bool,
    minimized: bool,
    effects_off: bool,
    animated_scene: bool,
}

impl PauseInputs {
    fn may_animate(self) -> bool {
        !self.reduced && !self.hidden && !self.minimized && !self.effects_off && self.animated_scene
    }

    /// Names of the inputs that differ from `before`.
    fn changed_from(self, before: Option<Self>) -> Vec<&'static str> {
        let Some(before) = before else {
            return vec!["initial"];
        };
        [
            ("reduced", self.reduced != before.reduced),
            ("hidden", self.hidden != before.hidden),
            ("minimized", self.minimized != before.minimized),
            ("effects_off", self.effects_off != before.effects_off),
            (
                "animated_scene",
                self.animated_scene != before.animated_scene,
            ),
        ]
        .into_iter()
        .filter_map(|(name, changed)| changed.then_some(name))
        .collect()
    }
}

/// The next frame time on a fixed cadence, resynchronising after an overrun.
fn next_frame(previous: Option<Instant>, now: Instant, interval: Duration) -> Instant {
    let candidate = previous.map_or(now + interval, |at| at + interval);
    if candidate <= now {
        now + interval
    } else {
        candidate
    }
}

/// Owns the active and outgoing scenes, the tier and the pause state of the main window.
pub struct EffectsHost {
    registry: SceneRegistry,
    backend: Backend,
    overrides: DevOverrides,
    setting: Option<EffectsTier>,
    policy: TierPolicy,
    background_speed: BackgroundSpeed,
    meter: RefCell<FrameMeter>,
    reduced: bool,
    hidden: bool,
    minimized: bool,
    palette_fading: bool,
    /// Palette a static scene keeps while the theme palette fades.
    held_palette: Cell<Option<Palette>>,
    current: Option<SceneLayer>,
    leaving: Option<SceneLayer>,
    fade: Option<Fade>,
    fade_reported: Cell<bool>,
    was_running: bool,
    /// Incremented each time frames start being scheduled again.
    runs: u64,
    /// Size and focus signals seen, to spot minimised replies that are already stale.
    window_signals: u64,
    pause: Option<PauseInputs>,
    /// Scene frames that arrived [`LATE_FRAME`] or more after the previous one
    /// while frames were scheduled throughout.
    late_frames: Cell<u64>,
    window_size: Option<WindowSize>,
}

impl std::fmt::Debug for EffectsHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectsHost")
            .field("scene", &self.scene_id())
            .field("leaving", &self.leaving.as_ref().map(|l| &l.id))
            .field("policy", &self.policy)
            .field("quality", &self.quality())
            .field("reduced", &self.reduced)
            .field("hidden", &self.hidden)
            .field("minimized", &self.minimized)
            .finish_non_exhaustive()
    }
}

impl EffectsHost {
    /// A host with no scene, hidden until the first [`Self::sync`].
    pub fn new(registry: SceneRegistry, backend: Backend) -> Self {
        let policy = TierPolicy::resolve(EffectsTier::Auto, backend);
        Self {
            registry,
            backend,
            overrides: DevOverrides::default(),
            setting: None,
            policy,
            background_speed: BackgroundSpeed::default(),
            meter: RefCell::new(FrameMeter::new(policy.ceiling())),
            reduced: false,
            hidden: true,
            minimized: false,
            palette_fading: false,
            held_palette: Cell::new(None),
            current: None,
            leaving: None,
            fade: None,
            fade_reported: Cell::new(false),
            was_running: false,
            runs: 0,
            window_signals: 0,
            pause: None,
            late_frames: Cell::new(0),
            window_size: None,
        }
    }

    /// The main window's host: builtin scenes, the active renderer and environment overrides.
    pub fn for_main_window(inputs: &EffectsInputs<'_>) -> Self {
        let mut host = Self::new(SceneRegistry::builtin(), RendererInfo::current().backend)
            .with_overrides(DevOverrides::from_env());
        host.sync(inputs);
        host
    }

    pub fn with_overrides(mut self, overrides: DevOverrides) -> Self {
        self.overrides = overrides;
        self
    }

    /// Applies theme, tier, reduced motion and visibility. Cheap when nothing changed.
    pub fn sync(&mut self, inputs: &EffectsInputs<'_>) {
        if self.window_size.is_none() {
            self.window_size = inputs.window_size.cloned();
        }
        let setting = self.overrides.tier.unwrap_or(inputs.tier);
        if self.setting != Some(setting) {
            self.setting = Some(setting);
            self.policy = TierPolicy::resolve(setting, self.backend);
            self.meter.get_mut().reset(self.policy.ceiling());
        }
        self.background_speed = inputs.background_speed;
        self.reduced = inputs.reduced;
        self.hidden = !inputs.visible;
        self.palette_fading = inputs.palette_fading;
        self.apply_scene(inputs.spec, inputs.now);
        self.settle();
    }

    pub fn set_minimized(&mut self, minimized: bool) {
        self.minimized = minimized;
        self.settle();
    }

    /// Drops the outgoing scene once its fade has finished at `now`.
    pub fn tick(&mut self, now: Instant) {
        if self.fade.is_some_and(|fade| fade.is_done(now)) {
            self.finish_fade();
        }
        self.settle();
    }

    /// True when frames are being scheduled: an animated scene, effects on,
    /// full motion and the main window shown and not minimised.
    pub fn is_running(&self) -> bool {
        self.may_animate() && !self.meter.borrow().is_off()
    }

    /// Whether settings and window state allow frames, ignoring a suspension
    /// caused by overload.
    fn may_animate(&self) -> bool {
        self.pause_inputs().may_animate()
    }

    fn pause_inputs(&self) -> PauseInputs {
        PauseInputs {
            reduced: self.reduced,
            hidden: self.hidden,
            minimized: self.minimized,
            effects_off: self.policy == TierPolicy::Off,
            animated_scene: self.layers().any(SceneLayer::animated),
        }
    }

    /// Scene frames that arrived far later than scheduled; see [`LATE_FRAME`].
    pub fn late_frames(&self) -> u64 {
        self.late_frames.get()
    }

    /// The palette the scene is drawn with. A static scene keeps the palette it
    /// had when a cross-fade began, so fade frames do not re-rasterise it.
    fn scene_palette(&self, live: Palette) -> Palette {
        if self.palette_fading && !self.is_running() {
            let held = self.held_palette.get().unwrap_or(live);
            self.held_palette.set(Some(held));
            held
        } else {
            self.held_palette.set(None);
            live
        }
    }

    /// Time between scene frames, or `None` when no frames are scheduled.
    pub fn tick_interval(&self) -> Option<Duration> {
        self.is_running().then(|| self.quality().interval())
    }

    pub fn quality(&self) -> Quality {
        self.meter.borrow().quality()
    }

    pub fn policy(&self) -> TierPolicy {
        self.policy
    }

    pub fn scene_id(&self) -> Option<&SceneId> {
        self.current.as_ref().map(|layer| &layer.id)
    }

    pub fn is_fading(&self) -> bool {
        self.leaving.is_some()
    }

    /// Opacity of the current and the outgoing scene at `at`.
    pub fn opacities(&self, at: Instant) -> (f32, f32) {
        match self.fade {
            Some(fade) => {
                let mix = fade.mix(at);
                (mix, fade.from_opacity * (1.0 - mix))
            }
            None => (1.0, 0.0),
        }
    }

    /// Window events that reveal minimised state; frames themselves need no subscription.
    pub fn subscription(&self) -> Subscription<EffectsMessage> {
        event::listen_with(window_signal)
    }

    pub fn update(&mut self, message: EffectsMessage, main: window::Id) -> Task<EffectsMessage> {
        match message {
            EffectsMessage::Window(id, _) | EffectsMessage::Minimized(id, ..) if id != main => {}
            EffectsMessage::Window(_, WindowSignal::Resized(size)) => {
                self.window_signals += 1;
                if let Some(shared) = &self.window_size {
                    shared.set(size);
                }
                self.set_minimized(size.width < 1.0 || size.height < 1.0);
            }
            EffectsMessage::Window(_, WindowSignal::Focused) => {
                self.window_signals += 1;
                self.set_minimized(false);
            }
            EffectsMessage::Window(id, WindowSignal::Unfocused) => {
                let asked = self.window_signals;
                return window::is_minimized(id)
                    .map(move |minimized| EffectsMessage::Minimized(id, asked, minimized));
            }
            EffectsMessage::Minimized(_, asked, minimized) => {
                if asked != self.window_signals {
                    // A restore or resize arrived after the query, so its answer is out of date.
                    tracing::info!(
                        ?minimized,
                        newer_signals = self.window_signals - asked,
                        "effects ignored a stale minimised reply"
                    );
                } else if let Some(minimized) = minimized {
                    self.set_minimized(minimized);
                }
            }
            EffectsMessage::FadeComplete => self.tick(Instant::now()),
        }
        Task::none()
    }

    /// The full-size scene layer; place it under the content with `Stack::push_under`.
    pub fn view(&self, palette: Palette) -> Element<'_, EffectsMessage> {
        if self.current.is_none() && self.leaving.is_none() {
            return space().into();
        }
        iced::widget::canvas(SceneCanvas {
            host: self,
            palette: self.scene_palette(palette),
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn layers(&self) -> impl Iterator<Item = &SceneLayer> {
        self.leaving.iter().chain(self.current.iter())
    }

    fn wanted_scene<'a>(&'a self, spec: &'a ThemeSpec) -> &'a SceneId {
        self.overrides.scene.as_ref().unwrap_or(&spec.effects.scene)
    }

    /// Scene seconds per wall second: theme speed, the scene's own pace and the
    /// user's background speed level. A level of None gives 0, which freezes the scene.
    fn layer_speed(&self, spec: &ThemeSpec, scene: &dyn AmbientScene) -> f32 {
        spec.motion.speed * scene.pace() * self.background_speed.factor()
    }

    fn apply_scene(&mut self, spec: &ThemeSpec, now: Instant) {
        let wanted = self.wanted_scene(spec).clone();
        let current_speed = self
            .current
            .as_ref()
            .filter(|layer| layer.id == wanted)
            .map(|layer| self.layer_speed(spec, layer.scene.as_ref()));
        if let (Some(speed), Some(layer)) = (current_speed, self.current.as_mut()) {
            layer.retune(&spec.effects, speed, now);
            return;
        }
        let next = self.registry.get(&wanted).map(|scene| {
            let speed = self.layer_speed(spec, scene.as_ref());
            SceneLayer::new(wanted, scene, &spec.effects, speed, now)
        });
        if next.is_none() && self.current.is_none() {
            return;
        }

        let (visible, _) = self.opacities(now);
        let previous = self.current.take();
        self.current = next;
        self.leaving = previous;
        let duration = if self.reduced {
            Duration::ZERO
        } else {
            Duration::from_millis(u64::from(spec.motion.transition_ms))
        };
        self.fade = Some(Fade {
            started: now,
            duration,
            from_opacity: visible,
        });
        self.fade_reported.set(false);
        if duration.is_zero() || (self.leaving.is_none() && self.current.is_none()) {
            self.finish_fade();
        }
    }

    fn finish_fade(&mut self) {
        self.leaving = None;
        self.fade = None;
    }

    /// Cross-fades need frames; without them switch instantly. Restarts frame
    /// sampling when frames resume so the pause does not read as overload.
    fn settle(&mut self) {
        let pause = self.pause_inputs();
        if self.pause != Some(pause) {
            tracing::info!(
                changed = ?pause.changed_from(self.pause),
                may_animate = pause.may_animate(),
                reduced = pause.reduced,
                hidden = pause.hidden,
                minimized = pause.minimized,
                effects_off = pause.effects_off,
                animated_scene = pause.animated_scene,
                "effects pause inputs changed"
            );
            self.pause = Some(pause);
        }
        let running = self.is_running();
        if !running && self.fade.is_some() {
            self.finish_fade();
        }
        if running && !self.was_running {
            self.runs += 1;
            self.meter.get_mut().restart();
        }
        self.was_running = running;
    }

    /// Counts and logs a scene frame that follows the previous one by
    /// [`LATE_FRAME`] or more although frames stayed scheduled.
    fn note_late_frame(&self, state: &FrameState, now: Instant) {
        if state.run != self.runs {
            return;
        }
        let Some(previous) = state.frame else {
            return;
        };
        let gap = now.saturating_duration_since(previous);
        if gap < LATE_FRAME {
            return;
        }
        let late = state
            .next_at
            .map_or(gap, |at| now.saturating_duration_since(at));
        self.late_frames.set(self.late_frames.get() + 1);
        tracing::info!(
            gap_ms = gap.as_millis() as u64,
            late_ms = late.as_millis() as u64,
            late_frames = self.late_frames.get(),
            "effects scene frame arrived late: the UI thread stalled or no redraw came"
        );
    }

    fn on_redraw(&self, state: &mut FrameState, now: Instant) -> Option<Action<EffectsMessage>> {
        if !self.may_animate() {
            return None;
        }
        let parked_until = self.meter.borrow().retry_at();
        let resumed = parked_until.is_some();
        if let Some(retry_at) = parked_until {
            if now + REDRAW_SLACK < retry_at {
                return Some(Action::request_redraw_at(retry_at));
            }
            self.meter.borrow_mut().retry(now + REDRAW_SLACK);
            state.next_at = None;
        }
        if state.next_at.is_none_or(|at| now + REDRAW_SLACK >= at) {
            if !resumed {
                self.note_late_frame(state, now);
            }
            state.frame = Some(now);
            state.run = self.runs;
            let quality = self.meter.borrow_mut().record_frame(now);
            let parked_until = self.meter.borrow().retry_at();
            if let Some(retry_at) = parked_until {
                // The frame just drawn is the last until the back-off ends.
                return Some(Action::request_redraw_at(retry_at));
            }
            state.next_at = Some(next_frame(state.next_at, now, quality.interval()));
        }
        let next = state.next_at?;
        if self.fade.is_some_and(|fade| fade.is_done(now)) && !self.fade_reported.replace(true) {
            return Some(Action::publish(EffectsMessage::FadeComplete));
        }
        Some(Action::request_redraw_at(next))
    }

    fn draw_layers(
        &self,
        renderer: &Renderer,
        size: Size,
        palette: Palette,
        state: &FrameState,
    ) -> Vec<Geometry> {
        let at = state.frame.filter(|_| self.is_running());
        let quality = self.quality();
        let (current, leaving) = match at {
            Some(at) => self.opacities(at),
            None => (1.0, 0.0),
        };
        let mut geometry = Vec::with_capacity(2);
        if let Some(layer) = self.leaving.as_ref().filter(|_| leaving > 0.0) {
            geometry.extend(layer.draw(renderer, size, palette, at, leaving, quality));
        }
        if let Some(layer) = self.current.as_ref().filter(|_| current > 0.0) {
            geometry.extend(layer.draw(renderer, size, palette, at, current, quality));
        }
        geometry
    }
}

struct SceneCanvas<'a> {
    host: &'a EffectsHost,
    palette: Palette,
}

impl canvas::Program<EffectsMessage> for SceneCanvas<'_> {
    type State = FrameState;

    fn update(
        &self,
        state: &mut FrameState,
        event: &Event,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<Action<EffectsMessage>> {
        let Event::Window(window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        self.host.on_redraw(state, *now)
    }

    fn draw(
        &self,
        state: &FrameState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        self.host
            .draw_layers(renderer, bounds.size(), self.palette, state)
    }
}

#[cfg(test)]
mod tests {
    use super::super::debug::DebugScene;
    use super::super::scene::NullScene;
    use super::super::tier::MAX_PARK;
    use super::*;

    const WGPU: Backend = Backend::Wgpu { low_power: true };

    fn spec(scene: &str) -> ThemeSpec {
        let mut spec = ThemeSpec {
            id: "t".into(),
            ..ThemeSpec::default()
        };
        spec.effects.scene = SceneId(scene.into());
        spec
    }

    fn registry() -> SceneRegistry {
        let mut registry = SceneRegistry::empty();
        registry.register(DebugScene);
        registry.register(NullScene);
        registry
    }

    struct Rig {
        host: EffectsHost,
        spec: ThemeSpec,
        tier: EffectsTier,
        background_speed: BackgroundSpeed,
        reduced: bool,
        visible: bool,
        palette_fading: bool,
        now: Instant,
    }

    impl Rig {
        fn new(scene: &str, backend: Backend) -> Self {
            let mut rig = Self {
                host: EffectsHost::new(registry(), backend),
                spec: spec(scene),
                tier: EffectsTier::High,
                background_speed: BackgroundSpeed::Normal,
                reduced: false,
                visible: true,
                palette_fading: false,
                now: Instant::now(),
            };
            rig.sync();
            rig
        }

        fn sync(&mut self) {
            let inputs = EffectsInputs {
                spec: &self.spec,
                tier: self.tier,
                background_speed: self.background_speed,
                reduced: self.reduced,
                visible: self.visible,
                palette_fading: self.palette_fading,
                now: self.now,
                window_size: None,
            };
            self.host.sync(&inputs);
        }

        fn advance(&mut self, by: Duration) -> Instant {
            self.now += by;
            self.now
        }
    }

    #[test]
    fn tick_interval_matches_the_tier() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        assert_eq!(rig.host.tick_interval(), Some(Quality::High.interval()));
        rig.tier = EffectsTier::Low;
        rig.sync();
        assert_eq!(rig.host.tick_interval(), Some(Duration::from_millis(100)));
        rig.tier = EffectsTier::Auto;
        rig.sync();
        assert_eq!(rig.host.tick_interval(), Some(Quality::High.interval()));
    }

    #[test]
    fn auto_on_tiny_skia_runs_at_the_low_rate() {
        let mut rig = Rig::new(DebugScene::ID, Backend::TinySkia);
        rig.tier = EffectsTier::Auto;
        rig.sync();
        assert_eq!(rig.host.tick_interval(), Some(Quality::Low.interval()));
    }

    #[test]
    fn no_ticks_when_off() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.tier = EffectsTier::Off;
        rig.sync();
        assert_eq!(rig.host.tick_interval(), None);
    }

    #[test]
    fn no_ticks_when_motion_is_reduced() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.reduced = true;
        rig.sync();
        assert_eq!(rig.host.tick_interval(), None);
    }

    #[test]
    fn no_ticks_when_hidden_to_tray_and_resumes_when_shown() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.visible = false;
        rig.sync();
        assert_eq!(rig.host.tick_interval(), None);
        rig.visible = true;
        rig.sync();
        assert!(rig.host.tick_interval().is_some());
    }

    #[test]
    fn no_ticks_when_minimised_and_resumes_on_restore() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let main = window::Id::unique();
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::ZERO)),
            main,
        );
        assert_eq!(rig.host.tick_interval(), None);
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::new(800.0, 600.0))),
            main,
        );
        assert!(rig.host.tick_interval().is_some());
        let asked = rig.host.window_signals;
        let _ = rig
            .host
            .update(EffectsMessage::Minimized(main, asked, Some(true)), main);
        assert_eq!(rig.host.tick_interval(), None);
        let _ = rig
            .host
            .update(EffectsMessage::Window(main, WindowSignal::Focused), main);
        assert!(rig.host.tick_interval().is_some());
    }

    #[test]
    fn main_window_resizes_update_the_shared_size_and_other_windows_do_not() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let shared = WindowSize::default();
        rig.host.window_size = Some(shared.clone());
        let main = window::Id::unique();
        let widget = window::Id::unique();
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::new(900.0, 640.0))),
            main,
        );
        assert_eq!(shared.get(), Some(Size::new(900.0, 640.0)));
        let _ = rig.host.update(
            EffectsMessage::Window(widget, WindowSignal::Resized(Size::new(300.0, 100.0))),
            main,
        );
        assert_eq!(shared.get(), Some(Size::new(900.0, 640.0)));
    }

    #[test]
    fn other_windows_do_not_pause_the_main_scene() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let main = window::Id::unique();
        let widget = window::Id::unique();
        let _ = rig.host.update(
            EffectsMessage::Window(widget, WindowSignal::Resized(Size::ZERO)),
            main,
        );
        assert!(rig.host.tick_interval().is_some());
    }

    #[test]
    fn static_scenes_and_no_scene_never_tick() {
        let mut rig = Rig::new(NullScene::ID, WGPU);
        assert_eq!(rig.host.scene_id(), Some(&SceneId(NullScene::ID.into())));
        assert_eq!(rig.host.tick_interval(), None);
        rig.spec = spec("");
        rig.sync();
        assert_eq!(rig.host.scene_id(), None);
        assert_eq!(rig.host.tick_interval(), None);
        rig.spec = spec("unregistered");
        rig.sync();
        assert_eq!(rig.host.scene_id(), None);
    }

    #[test]
    fn cross_fade_completes_and_drops_the_old_scene() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.spec = spec(NullScene::ID);
        rig.spec.motion.transition_ms = 400;
        let t0 = rig.advance(Duration::from_secs(1));
        rig.sync();
        assert!(rig.host.is_fading());
        assert!(rig.host.tick_interval().is_some(), "the fade needs frames");
        assert_eq!(rig.host.opacities(t0), (0.0, 1.0));

        let mid = t0 + Duration::from_millis(200);
        rig.host.tick(mid);
        let (current, leaving) = rig.host.opacities(mid);
        assert!((current - 0.5).abs() < 1e-4 && (leaving - 0.5).abs() < 1e-4);
        assert!(rig.host.is_fading());

        rig.host.tick(t0 + Duration::from_millis(400));
        assert!(!rig.host.is_fading());
        assert_eq!(rig.host.opacities(t0), (1.0, 0.0));
        assert_eq!(rig.host.scene_id(), Some(&SceneId(NullScene::ID.into())));
        assert_eq!(rig.host.tick_interval(), None);
    }

    #[test]
    fn interrupted_fade_continues_from_the_visible_opacity() {
        let mut rig = Rig::new(NullScene::ID, WGPU);
        rig.spec = spec(DebugScene::ID);
        rig.spec.motion.transition_ms = 400;
        let t0 = rig.advance(Duration::from_secs(1));
        rig.sync();
        rig.now = t0 + Duration::from_millis(200);
        rig.spec = spec("");
        rig.spec.motion.transition_ms = 400;
        rig.sync();
        let (_, leaving) = rig.host.opacities(rig.now);
        assert!((leaving - 0.5).abs() < 1e-4, "{leaving}");
        assert_eq!(rig.host.scene_id(), None);
    }

    #[test]
    fn scene_switches_instantly_without_frames() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.reduced = true;
        rig.sync();
        rig.spec = spec(NullScene::ID);
        rig.sync();
        assert!(!rig.host.is_fading());

        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.spec = spec(NullScene::ID);
        rig.spec.motion.transition_ms = 400;
        rig.sync();
        assert!(rig.host.is_fading());
        rig.visible = false;
        rig.sync();
        assert!(!rig.host.is_fading(), "pausing finishes the fade");
    }

    #[test]
    fn param_edits_retune_without_a_fade() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.spec.effects.params.insert("density".into(), 0.5);
        rig.spec.motion.speed = 2.0;
        rig.sync();
        assert!(!rig.host.is_fading());
        let layer = rig.host.current.as_ref().unwrap();
        assert_eq!(layer.params.get("density", 1.0), 0.5);
    }

    #[test]
    fn scene_clock_stays_continuous_across_speed_changes() {
        let t0 = Instant::now();
        let mut clock = SceneClock::new(1.0, t0);
        let t1 = t0 + Duration::from_secs(10);
        clock.set_speed(2.0, t1);
        assert!((clock.at(t1) - 10.0).abs() < 1e-4);
        assert!((clock.at(t1 + Duration::from_secs(1)) - 12.0).abs() < 1e-4);
        let wrapped = t0 + Duration::from_secs_f64(SCENE_TIME_WRAP);
        assert!(SceneClock::new(1.0, t0).at(wrapped).abs() < 1e-3);
    }

    #[test]
    fn redraws_schedule_frames_on_a_fixed_cadence() {
        let rig = Rig::new(DebugScene::ID, WGPU);
        let mut state = FrameState::default();
        let t0 = rig.now;
        let interval = Quality::High.interval();
        let action = rig.host.on_redraw(&mut state, t0);
        assert!(action.is_some());
        assert_eq!(state.frame, Some(t0));
        assert_eq!(state.next_at, Some(t0 + interval));

        // An unrelated early redraw keeps the frame and the schedule.
        let _ = rig.host.on_redraw(&mut state, t0 + interval / 2);
        assert_eq!(state.frame, Some(t0));
        assert_eq!(state.next_at, Some(t0 + interval));

        let late = t0 + interval + Duration::from_millis(5);
        let _ = rig.host.on_redraw(&mut state, late);
        assert_eq!(state.frame, Some(late));
        assert_eq!(state.next_at, Some(t0 + interval * 2));
    }

    #[test]
    fn redraws_schedule_nothing_when_paused() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.visible = false;
        rig.sync();
        let mut state = FrameState::default();
        assert!(rig.host.on_redraw(&mut state, rig.now).is_none());
        assert_eq!(state.frame, None);
    }

    #[test]
    fn overrunning_at_the_floor_parks_the_scene_then_resumes_after_the_back_off() {
        let mut rig = Rig::new(DebugScene::ID, Backend::TinySkia);
        rig.tier = EffectsTier::Low;
        rig.sync();
        let mut state = FrameState::default();
        let interval = Quality::Low.interval();
        let t0 = rig.now;
        // Frames at a third of the floor rate.
        let mut at = t0;
        let mut parked_at = None;
        for _ in 0..40 {
            let _ = rig.host.on_redraw(&mut state, at);
            if rig.host.meter.borrow().is_off() {
                parked_at = Some(at);
                break;
            }
            at += interval * 3;
        }
        let parked_at = parked_at.expect("sustained overrun parks the scene");
        assert!(!rig.host.is_running());
        assert_eq!(rig.host.tick_interval(), None);

        let retry_at = rig.host.meter.borrow().retry_at().unwrap();
        assert!(retry_at <= parked_at + MAX_PARK);
        let frame = state.frame;
        assert!(rig
            .host
            .on_redraw(&mut state, parked_at + Duration::from_secs(1))
            .is_some());
        assert_eq!(state.frame, frame, "no scene frame while parked");

        let resumed = retry_at + Duration::from_millis(1);
        let _ = rig.host.on_redraw(&mut state, resumed);
        assert!(!rig.host.meter.borrow().is_off());
        assert_eq!(state.frame, Some(resumed));
        assert_eq!(rig.host.late_frames(), 0, "a park is not a lost frame");
    }

    #[test]
    fn repeated_overruns_never_park_the_scene_past_the_cap() {
        let mut rig = Rig::new(DebugScene::ID, Backend::TinySkia);
        rig.tier = EffectsTier::Low;
        rig.sync();
        let mut state = FrameState::default();
        let slow = Quality::Low.interval() * 3;
        let mut at = rig.now;
        let mut parks = 0;
        while parks < 6 {
            let _ = rig.host.on_redraw(&mut state, at);
            let retry_at = rig.host.meter.borrow().retry_at();
            if let Some(retry_at) = retry_at {
                parks += 1;
                assert!(retry_at <= at + MAX_PARK, "park {parks} too long");
                at = retry_at;
            } else {
                at += slow;
            }
        }
    }

    #[test]
    fn a_stale_minimized_reply_is_ignored_after_restore() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let main = window::Id::unique();
        // The query goes out on focus loss; the window is restored before the reply lands.
        let _ = rig
            .host
            .update(EffectsMessage::Window(main, WindowSignal::Unfocused), main);
        let asked = rig.host.window_signals;
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::new(800.0, 600.0))),
            main,
        );
        let _ = rig
            .host
            .update(EffectsMessage::Minimized(main, asked, Some(true)), main);
        assert!(rig.host.tick_interval().is_some());

        let _ = rig
            .host
            .update(EffectsMessage::Window(main, WindowSignal::Unfocused), main);
        let _ = rig
            .host
            .update(EffectsMessage::Window(main, WindowSignal::Focused), main);
        let _ = rig.host.update(
            EffectsMessage::Minimized(main, rig.host.window_signals - 1, Some(true)),
            main,
        );
        assert!(rig.host.tick_interval().is_some(), "focus also outdates it");
    }

    #[test]
    fn a_stale_not_minimized_reply_does_not_undo_a_minimise() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let main = window::Id::unique();
        let asked = rig.host.window_signals;
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::ZERO)),
            main,
        );
        let _ = rig
            .host
            .update(EffectsMessage::Minimized(main, asked, Some(false)), main);
        assert_eq!(rig.host.tick_interval(), None);
    }

    #[test]
    fn a_lost_deadline_restarts_the_chain_on_the_next_redraw_and_is_counted() {
        let rig = Rig::new(DebugScene::ID, WGPU);
        let mut state = FrameState::default();
        let t0 = rig.now;
        let interval = Quality::High.interval();
        let _ = rig.host.on_redraw(&mut state, t0);
        assert_eq!(state.next_at, Some(t0 + interval));

        // The redraw at `t0 + interval` never came; an unrelated one does much later.
        let revived = t0 + Duration::from_secs(30);
        let action = rig.host.on_redraw(&mut state, revived);
        assert!(action.is_some());
        assert_eq!(state.frame, Some(revived));
        assert_eq!(state.next_at, Some(revived + interval));
        assert_eq!(rig.host.late_frames(), 1);

        // Back on cadence: nothing more is counted.
        let _ = rig.host.on_redraw(&mut state, revived + interval);
        assert_eq!(rig.host.late_frames(), 1);
    }

    #[test]
    fn frames_after_a_pause_are_not_counted_late() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let main = window::Id::unique();
        let mut state = FrameState::default();
        let _ = rig.host.on_redraw(&mut state, rig.now);
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::ZERO)),
            main,
        );
        let _ = rig.host.update(
            EffectsMessage::Window(main, WindowSignal::Resized(Size::new(800.0, 600.0))),
            main,
        );
        let later = rig.advance(Duration::from_secs(60));
        let _ = rig.host.on_redraw(&mut state, later);
        assert_eq!(state.frame, Some(later));
        assert_eq!(rig.host.late_frames(), 0);
    }

    #[test]
    fn pause_inputs_name_what_changed() {
        let running = PauseInputs {
            reduced: false,
            hidden: false,
            minimized: false,
            effects_off: false,
            animated_scene: true,
        };
        assert!(running.may_animate());
        assert_eq!(running.changed_from(None), ["initial"]);
        let minimized = PauseInputs {
            minimized: true,
            ..running
        };
        assert!(!minimized.may_animate());
        assert_eq!(minimized.changed_from(Some(running)), ["minimized"]);
        assert!(running.changed_from(Some(running)).is_empty());
    }

    #[test]
    fn scene_time_keeps_advancing_after_many_wraps() {
        let t0 = Instant::now();
        let clock = SceneClock::new(8.0, t0);
        let late = t0 + Duration::from_secs(72 * 3600) + Duration::from_millis(123);
        let step = Duration::from_millis(100);
        let a = clock.at(late);
        let b = clock.at(late + step);
        let advanced = (b - a).rem_euclid(SCENE_TIME_WRAP as f32);
        assert!((advanced - 0.8).abs() < 1e-3, "{a} -> {b}");
    }

    #[test]
    fn static_scene_keeps_its_palette_while_the_theme_fades() {
        let mut rig = Rig::new(NullScene::ID, WGPU);
        let start = rig.spec.palette;
        let mut later = start;
        later.accent = iced::Color::from_rgb(0.9, 0.1, 0.2);
        assert_ne!(start, later);

        assert_eq!(rig.host.scene_palette(start), start);
        rig.palette_fading = true;
        rig.sync();
        assert_eq!(rig.host.scene_palette(start), start);
        assert_eq!(
            rig.host.scene_palette(later),
            start,
            "fade frames reuse the held palette"
        );

        rig.palette_fading = false;
        rig.sync();
        assert_eq!(rig.host.scene_palette(later), later);
    }

    #[test]
    fn animated_scene_follows_the_palette_while_the_theme_fades() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        let start = rig.spec.palette;
        let mut later = start;
        later.accent = iced::Color::from_rgb(0.9, 0.1, 0.2);
        rig.palette_fading = true;
        rig.sync();
        assert_eq!(rig.host.scene_palette(later), later);
    }

    fn layer_seconds(rig: &Rig, after: Duration) -> f32 {
        rig.host.current.as_ref().unwrap().clock.at(rig.now + after)
    }

    #[test]
    fn background_speed_scales_scene_time() {
        for (level, expected) in [
            (BackgroundSpeed::None, 0.0),
            (BackgroundSpeed::Slow, 5.0),
            (BackgroundSpeed::Normal, 10.0),
            (BackgroundSpeed::Fast, 20.0),
        ] {
            let mut rig = Rig::new(DebugScene::ID, WGPU);
            rig.background_speed = level;
            rig.sync();
            let seconds = layer_seconds(&rig, Duration::from_secs(10));
            assert!((seconds - expected).abs() < 1e-4, "{level:?}: {seconds}");
        }
    }

    #[test]
    fn none_keeps_the_scene_still_and_schedules_no_frames() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.background_speed = BackgroundSpeed::None;
        rig.sync();
        assert!(!rig.host.is_running());
        assert_eq!(rig.host.tick_interval(), None);
        assert!(!rig.host.current.as_ref().unwrap().animated());
        let mut state = FrameState::default();
        assert!(rig.host.on_redraw(&mut state, rig.now).is_none());
        assert_eq!(state.frame, None);
    }

    #[test]
    fn switching_levels_keeps_scene_time_continuous() {
        let mut rig = Rig::new(DebugScene::ID, WGPU);
        rig.advance(Duration::from_secs(10));
        rig.background_speed = BackgroundSpeed::None;
        rig.sync();
        assert!((layer_seconds(&rig, Duration::ZERO) - 10.0).abs() < 1e-4);
        rig.advance(Duration::from_secs(5));
        assert!((layer_seconds(&rig, Duration::ZERO) - 10.0).abs() < 1e-4);
        rig.background_speed = BackgroundSpeed::Fast;
        rig.sync();
        assert!((layer_seconds(&rig, Duration::ZERO) - 10.0).abs() < 1e-4);
        assert!((layer_seconds(&rig, Duration::from_secs(1)) - 12.0).abs() < 1e-4);
    }

    #[test]
    fn reduced_motion_and_tier_off_still_stop_frames_at_any_level() {
        for level in [BackgroundSpeed::Normal, BackgroundSpeed::Fast] {
            let mut rig = Rig::new(DebugScene::ID, WGPU);
            rig.background_speed = level;
            rig.reduced = true;
            rig.sync();
            assert_eq!(rig.host.tick_interval(), None);
            rig.reduced = false;
            rig.tier = EffectsTier::Off;
            rig.sync();
            assert_eq!(rig.host.tick_interval(), None);
        }
    }

    #[test]
    fn scene_pace_multiplies_the_level_factor() {
        let registry = SceneRegistry::builtin();
        let at = Instant::now();
        let ten = at + Duration::from_secs(10);
        let seconds = |scene: &str| {
            let mut host = EffectsHost::new(registry.clone(), WGPU);
            let spec = spec(scene);
            host.sync(&EffectsInputs {
                spec: &spec,
                tier: EffectsTier::High,
                background_speed: BackgroundSpeed::Fast,
                reduced: false,
                visible: true,
                palette_fading: false,
                now: at,
                window_size: None,
            });
            host.current.as_ref().unwrap().clock.at(ten)
        };
        let rain = seconds("code_rain");
        let aurora = seconds("aurora");
        assert!((rain - 20.0).abs() < 1e-4, "{rain}");
        assert!((aurora - 80.0).abs() < 1e-3, "{aurora}");
    }

    #[test]
    fn every_builtin_scene_has_a_positive_finite_pace() {
        let registry = SceneRegistry::builtin();
        for id in registry.ids() {
            let scene = registry.get(&SceneId(id.into())).unwrap();
            let pace = scene.pace();
            assert!(pace.is_finite() && pace > 0.0, "{id}: {pace}");
        }
    }

    #[test]
    fn static_layer_is_rebuilt_only_when_its_inputs_change() {
        let layer = StaticLayer::new();
        let palette = Palette::default();
        let size = Size::new(800.0, 600.0);
        let key = StaticKey {
            palette,
            opacity: 1.0,
            quality: Quality::High,
        };
        assert!(layer.sync(size, key), "first draw builds the layer");
        assert!(!layer.sync(size, key), "an unchanged frame reuses it");
        assert!(layer.sync(Size::new(801.0, 600.0), key), "resize");
        let mut other = palette;
        other.accent = iced::Color::from_rgb(0.9, 0.1, 0.2);
        assert!(layer.sync(
            Size::new(801.0, 600.0),
            StaticKey {
                palette: other,
                ..key
            }
        ));
        assert!(layer.sync(
            Size::new(801.0, 600.0),
            StaticKey {
                palette: other,
                quality: Quality::Low,
                ..key
            }
        ));
        assert!(layer.sync(
            Size::new(801.0, 600.0),
            StaticKey {
                palette: other,
                quality: Quality::Low,
                opacity: 0.5
            }
        ));
        layer.invalidate();
        assert!(
            layer.sync(Size::new(801.0, 600.0), key),
            "param edits invalidate"
        );
    }

    #[test]
    fn only_the_grid_scene_has_a_static_layer() {
        let registry = SceneRegistry::builtin();
        let with_static: Vec<&str> = registry
            .ids()
            .filter(|id| {
                registry
                    .get(&SceneId((*id).into()))
                    .is_some_and(|s| s.has_static_layer())
            })
            .collect();
        assert_eq!(with_static, ["grid"]);
    }

    #[test]
    fn dev_overrides_parse() {
        let overrides = DevOverrides::parse(Some(" debug "), Some("HIGH"));
        assert_eq!(overrides.scene, Some(SceneId("debug".into())));
        assert_eq!(overrides.tier, Some(EffectsTier::High));
        assert_eq!(
            DevOverrides::parse(Some(""), Some("max")),
            DevOverrides::default()
        );
    }

    #[test]
    fn scene_override_replaces_the_theme_scene() {
        let mut host = EffectsHost::new(registry(), WGPU).with_overrides(DevOverrides {
            scene: Some(SceneId(DebugScene::ID.into())),
            tier: Some(EffectsTier::Low),
        });
        let spec = spec("");
        host.sync(&EffectsInputs {
            spec: &spec,
            tier: EffectsTier::High,
            background_speed: BackgroundSpeed::Normal,
            reduced: false,
            visible: true,
            palette_fading: false,
            now: Instant::now(),
            window_size: None,
        });
        assert_eq!(host.scene_id(), Some(&SceneId(DebugScene::ID.into())));
        assert_eq!(host.tick_interval(), Some(Quality::Low.interval()));
    }
}
