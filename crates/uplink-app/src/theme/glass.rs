//! Glass theme surfaces: whether an OS blur material can show through the main window, applying
//! and clearing that material, and the surface palette for real or frosted (opaque) glass.
//!
//! Real glass needs every one of: a wgpu renderer on a hardware adapter, a supported platform
//! (Windows material, KDE blur), a surface whose composite alpha mode is not opaque, and a
//! material call that succeeded. Only the first two are known before the window exists, so the
//! window is created transparent on that prediction and painted opaque until the last two are
//! confirmed. Anything short of all four keeps the deep-black palette with an opaque backdrop.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use iced::{window, Color, Task};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer};
use uplink_host::hostlog::HostLog;

use super::color::with_alpha;
use super::palette::Palette;
use super::spec::{Glass, GlassMaterial, ThemeSpec};
use crate::platform::renderer::{Backend, RendererInfo};

/// Card and sidebar alpha over the opaque backdrop when real glass is unavailable; low enough
/// for the ambient scene to diffuse through, high enough to keep text crisp.
pub const FROSTED_SURFACE_ALPHA: f32 = 0.82;
/// Default alpha of the control fill (buttons, inputs, chips) over a scene.
pub const CONTROL_SURFACE_ALPHA: f32 = 0.6;
/// Share of the gap between the backdrop tint and full opacity that cards add in real glass.
const REAL_SURFACE_LAYER: f32 = 0.5;
/// Overlays (modals, menus, tooltips) stay nearly solid so content behind them does not ghost.
const REAL_OVERLAY_LAYER: f32 = 0.85;
/// Alpha of the tint passed to Acrylic and Blur; the painted backdrop supplies the rest.
const MATERIAL_TINT_ALPHA: u8 = 96;

/// The platform facts that decide which OS material, if any, exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlassPlatform {
    Windows,
    LinuxKde,
    LinuxOther,
    Other,
}

impl GlassPlatform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::linux(
                std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
                std::env::var("KDE_FULL_SESSION").ok().as_deref(),
            )
        } else {
            Self::Other
        }
    }

    /// Classifies a Linux session; only KDE honours the window blur hint.
    pub fn linux(current_desktop: Option<&str>, kde_full_session: Option<&str>) -> Self {
        let kde_desktop = current_desktop.is_some_and(|desktops| {
            desktops
                .split(':')
                .any(|d| d.trim().eq_ignore_ascii_case("kde"))
        });
        let kde_session = kde_full_session.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
        if kde_desktop || kde_session {
            Self::LinuxKde
        } else {
            Self::LinuxOther
        }
    }
}

/// The decision made before the main window exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlassSupport {
    /// Create the window transparent and try this material once it is open.
    Material(GlassMaterial),
    /// Create an opaque window; glass themes use the frosted palette.
    Opaque,
}

impl GlassSupport {
    pub fn detect(platform: GlassPlatform, renderer: &RendererInfo, glass: &Glass) -> Self {
        let gpu = matches!(renderer.backend, Backend::Wgpu { .. }) && renderer.glass_capable;
        if !glass.enabled || !gpu {
            return Self::Opaque;
        }
        match platform {
            GlassPlatform::Windows => Self::Material(glass.material),
            GlassPlatform::LinuxKde => Self::Material(GlassMaterial::Blur),
            GlassPlatform::LinuxOther | GlassPlatform::Other => Self::Opaque,
        }
    }

    pub fn is_transparent(self) -> bool {
        matches!(self, Self::Material(_))
    }

    /// Sets the creation-only window flags; transparency cannot change after the window opens.
    pub fn configure_window(self, settings: &mut window::Settings) {
        settings.transparent = self.is_transparent();
        settings.blur = self.is_transparent() && cfg!(target_os = "linux");
    }
}

/// The composite alpha mode the renderer picked for its surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAlpha {
    /// No wgpu surface was reported (tiny-skia, or the log line was filtered out).
    Unknown,
    Opaque,
    /// Pre- or post-multiplied: the window's alpha reaches the compositor.
    Composited,
}

impl SurfaceAlpha {
    fn encode(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Opaque => 1,
            Self::Composited => 2,
        }
    }

    fn decode(value: u8) -> Self {
        match value {
            1 => Self::Opaque,
            2 => Self::Composited,
            _ => Self::Unknown,
        }
    }

    /// Reads iced_wgpu's `Selected format: .. with alpha mode: ..` line. iced only selects a
    /// multiplied mode when the surface offers one; anything else composites as opaque.
    pub fn from_renderer_log(message: &str) -> Option<Self> {
        if !message.contains("Selected format") {
            return None;
        }
        let (_, mode) = message.split_once("with alpha mode:")?;
        let mode = mode.trim();
        Some(
            if mode.starts_with("PreMultiplied") || mode.starts_with("PostMultiplied") {
                Self::Composited
            } else {
                Self::Opaque
            },
        )
    }
}

static OBSERVED_ALPHA: AtomicU8 = AtomicU8::new(0);

/// Tracing layer that records the surface alpha mode from iced_wgpu's compositor log, the only
/// place iced reports it. The log arrives through the `log` bridge of the global subscriber.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceAlphaProbe {
    slot: &'static AtomicU8,
}

impl Default for SurfaceAlphaProbe {
    fn default() -> Self {
        Self {
            slot: &OBSERVED_ALPHA,
        }
    }
}

impl SurfaceAlphaProbe {
    /// Filter directive that keeps the compositor's info lines visible to the probe whatever
    /// `RUST_LOG` says about the rest of the renderer.
    pub const DIRECTIVE: &'static str = "iced_wgpu::window::compositor=info";

    /// What the global probe has seen so far.
    pub fn observed() -> SurfaceAlpha {
        SurfaceAlpha::decode(OBSERVED_ALPHA.load(Ordering::Relaxed))
    }

    fn read(&self) -> SurfaceAlpha {
        SurfaceAlpha::decode(self.slot.load(Ordering::Relaxed))
    }
}

#[derive(Default)]
struct MessageField(Option<String>);

impl Visit for MessageField {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for SurfaceAlphaProbe {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        if self.read() != SurfaceAlpha::Unknown {
            return;
        }
        let mut message = MessageField::default();
        event.record(&mut message);
        if let Some(alpha) = message
            .0
            .as_deref()
            .and_then(SurfaceAlpha::from_renderer_log)
        {
            self.slot.store(alpha.encode(), Ordering::Relaxed);
        }
    }
}

/// Tries the preferred material first, then the rest in Mica, Acrylic, Blur order (Mica fails
/// on Windows 10; Acrylic can lag on resize, so it is not the first fallback choice twice).
pub struct MaterialChain;

impl MaterialChain {
    const CANONICAL: [GlassMaterial; 3] = [
        GlassMaterial::Mica,
        GlassMaterial::Acrylic,
        GlassMaterial::Blur,
    ];

    pub fn order(preferred: GlassMaterial) -> impl Iterator<Item = GlassMaterial> {
        std::iter::once(preferred).chain(
            Self::CANONICAL
                .into_iter()
                .filter(move |material| *material != preferred),
        )
    }

    /// Returns the first material `apply` accepted, or every failure joined.
    pub fn run<E: std::fmt::Display>(
        preferred: GlassMaterial,
        mut apply: impl FnMut(GlassMaterial) -> Result<(), E>,
    ) -> Result<GlassMaterial, String> {
        let mut failures = Vec::new();
        for material in Self::order(preferred) {
            match apply(material) {
                Ok(()) => return Ok(material),
                Err(err) => failures.push(format!("{material:?}: {err}")),
            }
        }
        Err(failures.join("; "))
    }
}

#[cfg(windows)]
fn apply_material(
    window: &dyn window::Window,
    preferred: GlassMaterial,
    tint: (u8, u8, u8, u8),
) -> Result<GlassMaterial, String> {
    MaterialChain::run(preferred, |material| match material {
        GlassMaterial::Mica => window_vibrancy::apply_mica(window, Some(true)),
        GlassMaterial::Acrylic => window_vibrancy::apply_acrylic(window, Some(tint)),
        GlassMaterial::Blur => window_vibrancy::apply_blur(window, Some(tint)),
    })
}

#[cfg(windows)]
fn clear_material(window: &dyn window::Window, material: GlassMaterial) -> Result<(), String> {
    match material {
        GlassMaterial::Mica => window_vibrancy::clear_mica(window),
        GlassMaterial::Acrylic => window_vibrancy::clear_acrylic(window),
        GlassMaterial::Blur => window_vibrancy::clear_blur(window),
    }
    .map_err(|err| err.to_string())
}

/// KDE blurs from the hint set at window creation; there is no call to make.
#[cfg(not(windows))]
fn apply_material(
    _window: &dyn window::Window,
    preferred: GlassMaterial,
    _tint: (u8, u8, u8, u8),
) -> Result<GlassMaterial, String> {
    match preferred {
        GlassMaterial::Blur if cfg!(target_os = "linux") => Ok(GlassMaterial::Blur),
        other => Err(format!("{other:?} is not available on this platform")),
    }
}

#[cfg(not(windows))]
fn clear_material(_window: &dyn window::Window, _material: GlassMaterial) -> Result<(), String> {
    Ok(())
}

/// How glass themes are painted right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlassMode {
    /// The active theme does not use glass; only the backdrop is forced opaque.
    Off,
    /// Glass theme without a usable material: opaque backdrop, frosted cards.
    Frosted,
    /// Glass theme over a confirmed OS material.
    Real(GlassMaterial),
}

impl GlassMode {
    /// Surface roles for this mode. Outside real glass the backdrop and overlays are opaque, so
    /// nothing of the desktop can show through a transparent window.
    pub fn surface_palette(self, palette: Palette, tint_alpha: f32) -> Palette {
        self.surface_palette_with_control(palette, tint_alpha, CONTROL_SURFACE_ALPHA)
    }

    /// As [`Self::surface_palette`] with an explicit control fill alpha. In `Off` the fill is
    /// composited over the opaque surface behind the control instead of a scene.
    pub fn surface_palette_with_control(
        self,
        palette: Palette,
        tint_alpha: f32,
        control_alpha: f32,
    ) -> Palette {
        let layer = |share: f32| tint_alpha + (1.0 - tint_alpha) * share;
        let control_alpha = control_alpha.clamp(0.0, 1.0);
        match self {
            Self::Off => Palette {
                base: with_alpha(palette.base, 1.0),
                control_alpha,
                ..palette
            },
            Self::Frosted => Palette {
                base: with_alpha(palette.base, 1.0),
                raised: with_alpha(palette.raised, FROSTED_SURFACE_ALPHA),
                panel: with_alpha(palette.panel, 1.0),
                control_alpha,
                ..palette
            },
            Self::Real(_) => Palette {
                base: with_alpha(palette.base, tint_alpha),
                raised: with_alpha(palette.raised, layer(REAL_SURFACE_LAYER)),
                panel: with_alpha(palette.panel, layer(REAL_OVERLAY_LAYER)),
                control_alpha,
                ..palette
            },
        }
    }
}

/// Result of a material call made on the main window.
#[derive(Debug, Clone)]
pub enum GlassEvent {
    Applied(Result<GlassMaterial, String>),
    Cleared(Result<(), String>),
}

/// A window call the state machine wants made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialAction {
    Apply(GlassMaterial),
    Clear(GlassMaterial),
}

static RESTART_NOTE: AtomicBool = AtomicBool::new(false);

/// Main-window glass lifecycle: launch decision, confirmation after open, theme switches.
#[derive(Debug, Clone)]
pub struct GlassState {
    support: GlassSupport,
    /// The machine could show glass had the window been created transparent.
    capable: bool,
    /// The window opened and its surface composites alpha.
    ready: bool,
    /// Real glass is impossible for this window (opaque surface or every material failed).
    blocked: bool,
    applied: Option<GlassMaterial>,
    in_flight: bool,
    enabled: bool,
    preferred: GlassMaterial,
    tint_alpha: f32,
    tint: (u8, u8, u8, u8),
    /// A restart was asked for and `needs_restart` has not cleared since.
    restart_asked: bool,
    restart_due: bool,
}

impl GlassState {
    pub fn launch(platform: GlassPlatform, renderer: &RendererInfo, spec: &ThemeSpec) -> Self {
        let support = GlassSupport::detect(platform, renderer, &spec.glass);
        let with_glass = Glass {
            enabled: true,
            ..spec.glass
        };
        let capable = GlassSupport::detect(platform, renderer, &with_glass).is_transparent();
        let state = Self {
            support,
            capable,
            ready: false,
            blocked: false,
            applied: None,
            in_flight: false,
            enabled: spec.glass.enabled,
            preferred: spec.glass.material,
            tint_alpha: spec.glass.tint_alpha,
            tint: Self::tint_of(spec),
            restart_asked: false,
            restart_due: false,
        };
        state.publish_restart_note();
        state
    }

    pub fn support(&self) -> GlassSupport {
        self.support
    }

    pub fn configure_window(&self, settings: &mut window::Settings) {
        self.support.configure_window(settings);
    }

    pub fn mode(&self) -> GlassMode {
        match (self.enabled, self.applied) {
            (false, _) => GlassMode::Off,
            (true, Some(material)) if !self.in_flight => GlassMode::Real(material),
            (true, _) => GlassMode::Frosted,
        }
    }

    /// The palette the main window paints with.
    pub fn palette(&self, palette: Palette, control_alpha: f32) -> Palette {
        self.mode()
            .surface_palette_with_control(palette, self.tint_alpha, control_alpha)
    }

    /// As [`GlassState::palette`] but never see-through: real glass falls back to frosted, for a
    /// transparent window that has lost its compositor.
    pub fn opaque_palette(&self, palette: Palette, control_alpha: f32) -> Palette {
        let mode = match self.mode() {
            GlassMode::Real(_) => GlassMode::Frosted,
            mode => mode,
        };
        mode.surface_palette_with_control(palette, self.tint_alpha, control_alpha)
    }

    /// True when the active theme wants glass but the window was created opaque for a theme
    /// without it; real glass then needs a restart.
    pub fn needs_restart(&self) -> bool {
        self.enabled && self.capable && !self.support.is_transparent()
    }

    /// Note for the theme picker while [`GlassState::needs_restart`] holds on the live window.
    pub fn restart_note() -> Option<&'static str> {
        RESTART_NOTE.load(Ordering::Relaxed).then_some(
            "Glass blur applies after the app restarts; until then it is painted opaque.",
        )
    }

    /// True once each time [`GlassState::needs_restart`] turns true; not again until it has
    /// cleared and returned.
    pub fn take_restart_request(&mut self) -> bool {
        std::mem::take(&mut self.restart_due)
    }

    /// Confirms the surface alpha once the main window is open and decides the first material.
    pub fn after_open(&mut self, alpha: SurfaceAlpha) -> Option<MaterialAction> {
        if !self.support.is_transparent() || self.ready || self.blocked {
            return None;
        }
        if alpha != SurfaceAlpha::Composited {
            self.blocked = true;
            return None;
        }
        self.ready = true;
        self.next_action()
    }

    /// Follows the active theme; returns a window call when glass must come or go.
    pub fn retarget(&mut self, spec: &ThemeSpec) -> Option<MaterialAction> {
        self.enabled = spec.glass.enabled;
        self.preferred = spec.glass.material;
        self.tint_alpha = spec.glass.tint_alpha;
        self.tint = Self::tint_of(spec);
        self.publish_restart_note();
        if !self.needs_restart() {
            self.restart_asked = false;
        } else if !self.restart_asked {
            self.restart_asked = true;
            self.restart_due = true;
        }
        self.next_action()
    }

    /// Records a finished window call; may ask for the opposite call if the theme changed
    /// while it ran.
    pub fn record(&mut self, event: &GlassEvent) -> Option<MaterialAction> {
        self.in_flight = false;
        match event {
            GlassEvent::Applied(Ok(material)) => self.applied = Some(*material),
            GlassEvent::Applied(Err(_)) => {
                self.applied = None;
                self.blocked = true;
            }
            // A failed clear leaves the material on; the opaque backdrop still covers it.
            GlassEvent::Cleared(result) => {
                if result.is_ok() {
                    self.applied = None;
                }
            }
        }
        self.next_action()
    }

    fn next_action(&mut self) -> Option<MaterialAction> {
        if !self.ready || self.blocked || self.in_flight {
            return None;
        }
        let action = match (self.enabled, self.applied) {
            (true, None) => MaterialAction::Apply(self.preferred),
            (false, Some(material)) => MaterialAction::Clear(material),
            _ => return None,
        };
        self.in_flight = true;
        Some(action)
    }

    /// Runs [`GlassState::after_open`] and turns its action into a window task.
    pub fn on_main_opened(&mut self, main: window::Id, alpha: SurfaceAlpha) -> Task<GlassEvent> {
        let action = self.after_open(alpha);
        HostLog::record(format_args!(
            "glass: support={:?} surface_alpha={alpha:?} blocked={}",
            self.support, self.blocked
        ));
        self.task(main, action)
    }

    /// Runs [`GlassState::retarget`] for the active theme; cheap when nothing changed.
    pub fn sync(&mut self, main: window::Id, spec: &ThemeSpec) -> Task<GlassEvent> {
        let unchanged = self.enabled == spec.glass.enabled
            && self.preferred == spec.glass.material
            && self.tint_alpha == spec.glass.tint_alpha
            && self.tint == Self::tint_of(spec);
        if unchanged {
            return Task::none();
        }
        let action = self.retarget(spec);
        self.task(main, action)
    }

    /// Runs [`GlassState::record`] for a finished call.
    pub fn update(&mut self, main: window::Id, event: GlassEvent) -> Task<GlassEvent> {
        match &event {
            GlassEvent::Applied(Ok(material)) => {
                HostLog::record(format_args!("glass: {material:?} applied"));
            }
            GlassEvent::Applied(Err(err)) => {
                HostLog::record(format_args!("glass: no material, painting opaque ({err})"));
            }
            GlassEvent::Cleared(Err(err)) => {
                tracing::warn!(%err, "clearing the window material failed")
            }
            GlassEvent::Cleared(Ok(())) => {}
        }
        let action = self.record(&event);
        self.task(main, action)
    }

    fn task(&self, main: window::Id, action: Option<MaterialAction>) -> Task<GlassEvent> {
        let tint = self.tint;
        match action {
            None => Task::none(),
            Some(MaterialAction::Apply(material)) => {
                window::run(main, move |w| apply_material(w, material, tint))
                    .map(GlassEvent::Applied)
            }
            Some(MaterialAction::Clear(material)) => {
                window::run(main, move |w| clear_material(w, material)).map(GlassEvent::Cleared)
            }
        }
    }

    fn tint_of(spec: &ThemeSpec) -> (u8, u8, u8, u8) {
        let [r, g, b, _] = spec.palette.base.into_rgba8();
        (r, g, b, MATERIAL_TINT_ALPHA)
    }

    fn publish_restart_note(&self) {
        RESTART_NOTE.store(self.needs_restart(), Ordering::Relaxed);
    }
}

/// WCAG 2 relative luminance of the colour's RGB, ignoring alpha.
pub fn relative_luminance(color: Color) -> f32 {
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// WCAG 2 contrast ratio between two opaque colours, 1..=21.
pub fn contrast_ratio(a: Color, b: Color) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// `top` painted over the opaque `bottom` with source-over blending.
pub fn composite(top: Color, bottom: Color) -> Color {
    let a = top.a.clamp(0.0, 1.0);
    let mix = |t: f32, b: f32| t * a + b * (1.0 - a);
    Color::from_rgba(
        mix(top.r, bottom.r),
        mix(top.g, bottom.g),
        mix(top.b, bottom.b),
        1.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::parse_hex;
    use crate::theme::ThemeRegistry;

    fn renderer(backend: Backend, hardware: bool) -> RendererInfo {
        RendererInfo {
            glass_capable: matches!(backend, Backend::Wgpu { .. }) && hardware,
            backend,
            adapter_name: Some(
                if hardware {
                    "GPU"
                } else {
                    "Microsoft Basic Render Driver"
                }
                .into(),
            ),
        }
    }

    const WGPU: Backend = Backend::Wgpu { low_power: true };

    fn glass_spec() -> ThemeSpec {
        ThemeRegistry::builtin().get("glass").clone()
    }

    fn on(material: GlassMaterial) -> Glass {
        Glass {
            enabled: true,
            material,
            tint_alpha: 0.7,
        }
    }

    #[test]
    fn software_adapters_and_tiny_skia_stay_opaque_on_windows_11() {
        let glass = on(GlassMaterial::Mica);
        for info in [
            renderer(WGPU, false),
            renderer(Backend::TinySkia, false),
            renderer(Backend::TinySkia, true),
        ] {
            assert_eq!(
                GlassSupport::detect(GlassPlatform::Windows, &info, &glass),
                GlassSupport::Opaque,
                "{info:?}"
            );
        }
    }

    #[test]
    fn windows_gpu_tries_the_theme_material() {
        let info = renderer(WGPU, true);
        for material in [
            GlassMaterial::Mica,
            GlassMaterial::Acrylic,
            GlassMaterial::Blur,
        ] {
            assert_eq!(
                GlassSupport::detect(GlassPlatform::Windows, &info, &on(material)),
                GlassSupport::Material(material)
            );
        }
    }

    #[test]
    fn windows_10_falls_back_from_mica_to_acrylic() {
        let mut tried = Vec::new();
        let picked = MaterialChain::run(GlassMaterial::Mica, |m| {
            tried.push(m);
            if m == GlassMaterial::Mica {
                Err("UnsupportedPlatformVersion")
            } else {
                Ok(())
            }
        });
        assert_eq!(picked, Ok(GlassMaterial::Acrylic));
        assert_eq!(tried, [GlassMaterial::Mica, GlassMaterial::Acrylic]);
    }

    #[test]
    fn chain_tries_each_material_once_and_reports_all_failures() {
        let order: Vec<_> = MaterialChain::order(GlassMaterial::Blur).collect();
        assert_eq!(
            order,
            [
                GlassMaterial::Blur,
                GlassMaterial::Mica,
                GlassMaterial::Acrylic
            ]
        );
        let err = MaterialChain::run(GlassMaterial::Mica, |_| Err("no")).unwrap_err();
        assert_eq!(err.matches("no").count(), 3);
    }

    #[test]
    fn linux_blurs_on_kde_only() {
        let info = renderer(WGPU, true);
        let glass = on(GlassMaterial::Mica);
        let kde = GlassPlatform::linux(Some("KDE"), None);
        assert_eq!(kde, GlassPlatform::LinuxKde);
        assert_eq!(
            GlassPlatform::linux(None, Some("true")),
            GlassPlatform::LinuxKde
        );
        assert_eq!(
            GlassSupport::detect(kde, &info, &glass),
            GlassSupport::Material(GlassMaterial::Blur)
        );
        for desktop in [Some("GNOME"), Some("ubuntu:GNOME"), None] {
            let platform = GlassPlatform::linux(desktop, None);
            assert_eq!(platform, GlassPlatform::LinuxOther);
            assert_eq!(
                GlassSupport::detect(platform, &info, &glass),
                GlassSupport::Opaque
            );
        }
        assert_eq!(
            GlassSupport::detect(kde, &renderer(Backend::TinySkia, true), &glass),
            GlassSupport::Opaque
        );
    }

    #[test]
    fn themes_without_glass_and_other_platforms_stay_opaque() {
        let info = renderer(WGPU, true);
        let off = Glass {
            enabled: false,
            ..on(GlassMaterial::Mica)
        };
        assert_eq!(
            GlassSupport::detect(GlassPlatform::Windows, &info, &off),
            GlassSupport::Opaque
        );
        assert_eq!(
            GlassSupport::detect(GlassPlatform::Other, &info, &on(GlassMaterial::Mica)),
            GlassSupport::Opaque
        );
    }

    #[test]
    fn window_transparency_follows_the_decision() {
        let mut settings = window::Settings::default();
        GlassSupport::Material(GlassMaterial::Mica).configure_window(&mut settings);
        assert!(settings.transparent);
        GlassSupport::Opaque.configure_window(&mut settings);
        assert!(!settings.transparent);
        assert!(!settings.blur);
    }

    #[test]
    fn reads_the_selected_alpha_mode_from_the_renderer_log() {
        let line = |mode: &str| format!("Selected format: Bgra8UnormSrgb with alpha mode: {mode}");
        assert_eq!(
            SurfaceAlpha::from_renderer_log(&line("PostMultiplied")),
            Some(SurfaceAlpha::Composited)
        );
        assert_eq!(
            SurfaceAlpha::from_renderer_log(&line("PreMultiplied")),
            Some(SurfaceAlpha::Composited)
        );
        for mode in ["Auto", "Opaque", "Inherit"] {
            assert_eq!(
                SurfaceAlpha::from_renderer_log(&line(mode)),
                Some(SurfaceAlpha::Opaque)
            );
        }
        assert_eq!(
            SurfaceAlpha::from_renderer_log("Available alpha modes: [Opaque]"),
            None
        );
    }

    #[test]
    fn probe_layer_records_the_alpha_from_a_log_event() {
        use tracing_subscriber::layer::SubscriberExt;
        let slot: &'static AtomicU8 = Box::leak(Box::new(AtomicU8::new(0)));
        let probe = SurfaceAlphaProbe { slot };
        let subscriber = tracing_subscriber::registry().with(probe);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("unrelated");
            tracing::info!("Selected format: Bgra8Unorm with alpha mode: PreMultiplied");
        });
        assert_eq!(probe.read(), SurfaceAlpha::Composited);
    }

    fn launched(support_glass: bool) -> GlassState {
        let spec = glass_spec();
        let info = renderer(WGPU, support_glass);
        GlassState::launch(GlassPlatform::Windows, &info, &spec)
    }

    #[test]
    fn real_glass_needs_a_composited_surface_and_a_material() {
        let mut state = launched(true);
        assert!(state.support().is_transparent());
        assert_eq!(state.mode(), GlassMode::Frosted, "opaque until confirmed");
        let action = state.after_open(SurfaceAlpha::Composited);
        assert_eq!(action, Some(MaterialAction::Apply(GlassMaterial::Mica)));
        assert_eq!(state.mode(), GlassMode::Frosted);
        assert_eq!(
            state.record(&GlassEvent::Applied(Ok(GlassMaterial::Acrylic))),
            None
        );
        assert_eq!(state.mode(), GlassMode::Real(GlassMaterial::Acrylic));

        let mut opaque_surface = launched(true);
        for alpha in [SurfaceAlpha::Opaque, SurfaceAlpha::Unknown] {
            assert_eq!(opaque_surface.after_open(alpha), None);
            assert_eq!(opaque_surface.mode(), GlassMode::Frosted);
        }

        let mut failed = launched(true);
        failed.after_open(SurfaceAlpha::Composited);
        assert_eq!(failed.record(&GlassEvent::Applied(Err("x".into()))), None);
        assert_eq!(failed.mode(), GlassMode::Frosted);
        assert_eq!(failed.retarget(&glass_spec()), None, "never retried");
    }

    #[test]
    fn the_opaque_palette_paints_real_glass_frosted() {
        let mut state = launched(true);
        state.after_open(SurfaceAlpha::Composited);
        state.record(&GlassEvent::Applied(Ok(GlassMaterial::Mica)));
        assert_eq!(state.mode(), GlassMode::Real(GlassMaterial::Mica));
        let p = glass_spec().palette;
        let real = state.palette(p, CONTROL_SURFACE_ALPHA);
        assert!(real.base.a < 1.0);
        let opaque = state.opaque_palette(p, CONTROL_SURFACE_ALPHA);
        assert_eq!(
            opaque,
            GlassMode::Frosted.surface_palette(p, glass_spec().glass.tint_alpha)
        );
        assert_eq!(opaque.base.a, 1.0);
        assert_eq!(opaque.panel.a, 1.0);

        let frosted = launched(false);
        assert_eq!(
            frosted.opaque_palette(p, CONTROL_SURFACE_ALPHA),
            frosted.palette(p, CONTROL_SURFACE_ALPHA)
        );
    }

    #[test]
    fn software_adapter_never_touches_the_window() {
        let mut state = launched(false);
        assert_eq!(state.support(), GlassSupport::Opaque);
        assert_eq!(state.after_open(SurfaceAlpha::Composited), None);
        assert_eq!(state.mode(), GlassMode::Frosted);
        assert!(!state.needs_restart());
    }

    #[test]
    fn theme_switches_clear_and_restore_the_material() {
        let registry = ThemeRegistry::builtin();
        let mut state = launched(true);
        state.after_open(SurfaceAlpha::Composited);
        state.record(&GlassEvent::Applied(Ok(GlassMaterial::Mica)));

        let hacker = registry.get("hacker");
        assert!(!hacker.glass.enabled);
        assert_eq!(
            state.retarget(hacker),
            Some(MaterialAction::Clear(GlassMaterial::Mica))
        );
        assert_eq!(state.mode(), GlassMode::Off);
        assert_eq!(state.record(&GlassEvent::Cleared(Ok(()))), None);

        assert_eq!(
            state.retarget(&glass_spec()),
            Some(MaterialAction::Apply(GlassMaterial::Mica))
        );
        // Switching away while the apply runs clears it as soon as it lands.
        assert_eq!(state.retarget(hacker), None);
        assert_eq!(
            state.record(&GlassEvent::Applied(Ok(GlassMaterial::Mica))),
            Some(MaterialAction::Clear(GlassMaterial::Mica))
        );
    }

    #[test]
    fn glass_chosen_on_an_opaque_window_asks_for_a_restart() {
        let registry = ThemeRegistry::builtin();
        let info = renderer(WGPU, true);
        let mut state = GlassState::launch(GlassPlatform::Windows, &info, registry.get("tron"));
        assert_eq!(state.support(), GlassSupport::Opaque);
        assert!(!state.needs_restart());
        assert_eq!(state.retarget(&glass_spec()), None);
        assert!(state.needs_restart());
        assert_eq!(state.mode(), GlassMode::Frosted);
    }

    #[test]
    fn the_restart_request_fires_once_until_the_need_clears() {
        let registry = ThemeRegistry::builtin();
        let info = renderer(WGPU, true);
        let mut state = GlassState::launch(GlassPlatform::Windows, &info, registry.get("tron"));
        assert!(!state.take_restart_request());
        state.retarget(&glass_spec());
        assert!(state.take_restart_request());
        state.retarget(&glass_spec());
        assert!(!state.take_restart_request());
        state.retarget(registry.get("hacker"));
        assert!(!state.needs_restart());
        state.retarget(&glass_spec());
        assert!(state.take_restart_request());
    }

    #[test]
    fn outside_real_glass_the_window_is_painted_opaque() {
        let registry = ThemeRegistry::builtin();
        for id in [
            "glass",
            "arcane",
            "hacker",
            "tron",
            "bubblegum",
            "haze",
            "dragonfire",
        ] {
            let mut palette = registry.get(id).palette;
            palette.base = with_alpha(palette.base, 0.3);
            palette.panel = with_alpha(palette.panel, 0.3);
            for mode in [GlassMode::Off, GlassMode::Frosted] {
                let p = mode.surface_palette(palette, 0.4);
                assert_eq!(p.base.a, 1.0, "{id} {mode:?} backdrop");
                if mode == GlassMode::Frosted {
                    assert_eq!(p.panel.a, 1.0, "{id} overlays");
                    assert_eq!(p.raised.a, FROSTED_SURFACE_ALPHA);
                }
                for surface in [p.raised, p.panel] {
                    assert_eq!(composite(surface, p.base).a, 1.0);
                }
            }
        }
    }

    #[test]
    fn real_glass_layers_surfaces_over_the_tint() {
        let p = glass_spec().palette;
        let real = GlassMode::Real(GlassMaterial::Mica).surface_palette(p, 0.6);
        assert!((real.base.a - 0.6).abs() < 1e-6);
        assert!(real.raised.a > real.base.a && real.raised.a < 1.0);
        assert!(real.panel.a > real.raised.a && real.panel.a < 1.0);
        assert_eq!(real.text, p.text);
    }

    #[test]
    fn status_colours_pass_aa_on_every_glass_surface() {
        let p = glass_spec().palette;
        let frosted = GlassMode::Frosted.surface_palette(p, 0.7);
        let surfaces = [
            ("panel", p.panel),
            ("raised", p.raised),
            ("base", p.base),
            ("frosted card", composite(frosted.raised, frosted.base)),
        ];
        for (name, bg) in surfaces {
            for (role, fg) in [
                ("success", p.success),
                ("warning", p.warning),
                ("danger", p.danger),
                ("info", p.info),
                ("text", p.text),
                ("text_secondary", p.text_secondary),
                ("text_muted", p.text_muted),
                ("accent", p.accent),
                ("accent2", p.accent2),
            ] {
                let ratio = contrast_ratio(fg, bg);
                assert!(ratio >= 4.5, "{role} on {name}: {ratio:.2}");
            }
        }
        assert!(contrast_ratio(p.text_inverse, p.accent) >= 4.5);
        assert!(contrast_ratio(p.text_inverse, p.accent2) >= 4.5);
    }

    #[test]
    fn control_fill_is_translucent_in_every_mode() {
        let registry = ThemeRegistry::builtin();
        for id in [
            "glass",
            "arcane",
            "hacker",
            "tron",
            "bubblegum",
            "haze",
            "dragonfire",
        ] {
            let p = registry.get(id).palette;
            for mode in [
                GlassMode::Off,
                GlassMode::Frosted,
                GlassMode::Real(GlassMaterial::Mica),
            ] {
                let s = mode.surface_palette(p, 0.6);
                let control = s.control();
                assert_eq!(
                    control.a, CONTROL_SURFACE_ALPHA,
                    "{id} {mode:?} control alpha"
                );
                assert_eq!(CONTROL_SURFACE_ALPHA, 0.6);
                assert_ne!(
                    (control.r, control.g, control.b),
                    (s.raised.r, s.raised.g, s.raised.b),
                    "{id} control differs from raised"
                );
                let backdrop = with_alpha(s.base, 1.0);
                let ratio = contrast_ratio(s.text, composite(control, backdrop));
                assert!(ratio >= 4.5, "{id} {mode:?} text on control: {ratio:.2}");
            }
        }
    }

    #[test]
    fn every_control_fill_level_maps_to_its_alpha_and_keeps_text_readable() {
        use crate::config::ControlFill;
        let registry = ThemeRegistry::builtin();
        for theme in registry.all() {
            let id = &theme.id;
            let p = theme.palette;
            for level in ControlFill::ALL {
                for mode in [
                    GlassMode::Off,
                    GlassMode::Frosted,
                    GlassMode::Real(GlassMaterial::Mica),
                ] {
                    let s = mode.surface_palette_with_control(p, 0.6, level.alpha());
                    assert_eq!(s.control().a, level.alpha(), "{id} {mode:?} {level:?}");
                    let base = with_alpha(s.base, 1.0);
                    let surfaces = [
                        ("base", base),
                        ("raised", composite(s.raised, base)),
                        ("panel", composite(s.panel, base)),
                    ];
                    for (name, under) in surfaces {
                        let ratio = contrast_ratio(s.text, composite(s.control(), under));
                        assert!(
                            ratio >= 4.5,
                            "{id} {mode:?} {level:?} over {name}: {ratio:.2}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn control_alpha_follows_the_requested_strength() {
        let p = glass_spec().palette;
        for mode in [GlassMode::Off, GlassMode::Frosted] {
            let s = mode.surface_palette_with_control(p, 0.6, 0.3);
            assert_eq!(s.control().a, 0.3, "{mode:?}");
        }
    }

    #[test]
    fn glass_is_deep_black_with_glass_enabled() {
        let spec = glass_spec();
        assert!(spec.glass.enabled);
        assert_eq!(spec.effects.scene.0, "aurora");
        for bg in [spec.palette.base, spec.palette.raised, spec.palette.panel] {
            assert!(relative_luminance(bg) < 0.01);
            assert_eq!(bg.a, 1.0);
        }
    }

    #[test]
    fn contrast_ratio_matches_wcag_reference_values() {
        let black = parse_hex("#000000").unwrap();
        let white = parse_hex("#ffffff").unwrap();
        assert!((contrast_ratio(black, white) - 21.0).abs() < 1e-3);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 1e-6);
    }
}
