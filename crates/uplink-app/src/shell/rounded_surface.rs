//! Rounded corners of the main window on Linux and Windows: the window is created transparent
//! and the app paints a rounded background with fully transparent corners.
//!
//! - Transparency is fixed when the window is created, so the launch decides it: the setting on
//!   with the themed frame, the GPU renderer (tiny-skia presents without alpha) and, on Linux, a
//!   compositor running (Windows always composes). A Windows window that a glass theme already
//!   created transparent counts too, so turning the setting on there needs no restart. A surface
//!   that turns out to composite opaquely blocks it after opening.
//! - A transparent window can always paint opaque and square, so turning the setting off is live
//!   and the window follows an X11 compositor stopping and starting live. A window created opaque
//!   can never become see-through; turning the setting on, or a compositor appearing after such
//!   a launch, asks for a restart instead.

use std::sync::atomic::{AtomicU8, Ordering};

use iced::{window, Color, Theme};
use uplink_host::compositor::Compositing;
use uplink_host::hostlog::HostLog;

use crate::config::{TitleBar, UiConfig};
use crate::platform::renderer::{Backend, RendererInfo};
use crate::platform::window_shape::{CornerSupport, SYSTEM_FRAME_REASON};
use crate::theme::glass::SurfaceAlpha;

/// Setting name used in the restart prompt.
pub const RESTART_REASON: &str = "Rounded window corners";
pub const GPU_REASON: &str = "Rounded corners need the GPU graphics mode";
pub const COMPOSITOR_REASON: &str =
    "Rounded corners need a desktop compositor, and none is running";
pub const DRIVER_REASON: &str = "The graphics driver cannot draw see-through windows";
pub const COMPOSITOR_OFF_NOTE: &str = "Square while the desktop compositor is off";

/// What the rounded corners setting can do in this session, as published for the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceState {
    /// The software renderer cannot present transparent pixels.
    NeedsGpu,
    /// The window was created opaque and no compositor runs.
    NoCompositor,
    /// The window was created transparent but its surface composites opaquely.
    Blocked,
    /// The window is transparent and a compositor blends it.
    Live,
    /// The window is transparent but the compositor stopped; it paints square until it returns.
    CompositorOff,
    /// The window was created opaque and could be transparent if created again.
    AfterRestart,
}

impl SurfaceState {
    const ALL: [Self; 6] = [
        Self::NeedsGpu,
        Self::NoCompositor,
        Self::Blocked,
        Self::Live,
        Self::CompositorOff,
        Self::AfterRestart,
    ];

    fn encode(self) -> u8 {
        Self::ALL
            .iter()
            .position(|s| *s == self)
            .map_or(0, |i| i as u8 + 1)
    }

    fn decode(value: u8) -> Option<Self> {
        Self::ALL.get(usize::from(value).checked_sub(1)?).copied()
    }
}

/// What a compositor change means for the open main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    None,
    /// The transparent window must paint opaque and square.
    GoSquare,
    /// The transparent window can paint rounded again.
    GoRounded,
    /// The opaque window could be rounded if created again.
    NeedsRestart,
}

static PUBLISHED: AtomicU8 = AtomicU8::new(0);

/// The platforms that can paint rounded corners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// The main window's transparency decision and how it is painted now.
#[derive(Debug, Clone)]
pub struct RoundedSurface {
    os: Os,
    wgpu: bool,
    created_transparent: bool,
    blocked: bool,
    compositing_now: Compositing,
    /// Whether an X11 compositor can come and go while the app runs.
    watch: bool,
    /// Last seen "rounded with the themed frame"; a change to it may need a restart.
    wanted: bool,
}

impl RoundedSurface {
    /// Decides before the main window is created and publishes the state for the settings page.
    pub fn launch(
        config: &UiConfig,
        renderer: &RendererInfo,
        compositing: Compositing,
        glass_transparent: bool,
    ) -> Self {
        let wgpu = matches!(renderer.backend, Backend::Wgpu { .. });
        let os = Os::current();
        let x11 = os == Os::Linux && !uplink_host::widgets::desktop_linux::wayland_session();
        let surface = Self::decide(os, config, wgpu, compositing, x11, glass_transparent);
        if os != Os::Other {
            HostLog::record(format_args!(
                "rounded corners: compositing={compositing:?} wgpu={wgpu} transparent={}",
                surface.created_transparent
            ));
        }
        surface.publish();
        surface
    }

    /// Asks the session whether a compositor runs: Linux asks the session, Windows always
    /// composes, and both need the GPU renderer.
    pub fn detect_compositing(renderer: &RendererInfo) -> Compositing {
        if !matches!(renderer.backend, Backend::Wgpu { .. }) {
            Compositing::Unknown
        } else if cfg!(target_os = "linux") {
            Compositing::detect()
        } else if cfg!(windows) {
            Compositing::Composited
        } else {
            Compositing::Unknown
        }
    }

    /// [`RoundedSurface::launch`] without the session probes or publishing.
    pub(in crate::shell) fn decide(
        os: Os,
        config: &UiConfig,
        wgpu: bool,
        compositing: Compositing,
        x11: bool,
        glass_transparent: bool,
    ) -> Self {
        let wanted = wants_rounded(config);
        let composited = compositing == Compositing::Composited;
        let transparent = match os {
            Os::Linux => wanted && composited,
            Os::Windows => (wanted || glass_transparent) && composited,
            Os::Other => false,
        };
        Self {
            os,
            wgpu,
            created_transparent: transparent && wgpu,
            blocked: false,
            compositing_now: compositing,
            watch: x11 && wgpu,
            wanted,
        }
    }

    /// Adds transparency to the creation settings; never clears what glass asked for, and never
    /// touches the blur hint.
    pub fn configure_window(&self, settings: &mut window::Settings) {
        settings.transparent |= self.created_transparent;
    }

    pub fn created_transparent(&self) -> bool {
        self.created_transparent
    }

    /// Whether the X11 compositor watch is worth running.
    pub fn watches_compositor(&self) -> bool {
        self.watch
    }

    /// Confirms the surface alpha once the main window is open; a transparent window whose
    /// surface composites opaquely paints square for the rest of the session.
    pub fn on_main_opened(&mut self, alpha: SurfaceAlpha) {
        if self.created_transparent && alpha != SurfaceAlpha::Composited {
            self.blocked = true;
            HostLog::record(format_args!(
                "rounded corners: surface alpha {alpha:?} cannot show transparent corners; painting square"
            ));
        }
        self.publish();
    }

    /// Follows the X11 compositor. `Unknown` never changes a launched window.
    pub fn on_compositing_changed(&mut self, now: Compositing, config: &UiConfig) -> Transition {
        if now == Compositing::Unknown || now == self.compositing_now {
            return Transition::None;
        }
        let before = std::mem::replace(&mut self.compositing_now, now);
        if self.os == Os::Linux {
            HostLog::record(format_args!("rounded corners: compositing is now {now:?}"));
        }
        self.publish();
        let live = self.created_transparent && !self.blocked;
        match now {
            Compositing::NotComposited if live => Transition::GoSquare,
            Compositing::Composited if live => Transition::GoRounded,
            Compositing::Composited
                if !self.created_transparent
                    && before == Compositing::NotComposited
                    && self.os == Os::Linux
                    && self.wgpu
                    && wants_rounded(config) =>
            {
                Transition::NeedsRestart
            }
            _ => Transition::None,
        }
    }

    /// Follows a configuration change; returns the restart reason when the setting was just
    /// turned on (or the themed frame chosen with it on) and only a new window can show it.
    pub fn on_config(&mut self, config: &UiConfig) -> Option<&'static str> {
        let wanted = wants_rounded(config);
        let was = std::mem::replace(&mut self.wanted, wanted);
        (self.os != Os::Other && wanted && !was && self.state() == SurfaceState::AfterRestart)
            .then_some(RESTART_REASON)
    }

    /// The radius the main window paints with; 0 paints square and opaque exactly as without
    /// the setting.
    pub fn radius(&self, config: &UiConfig, maximized: bool) -> f32 {
        let paints_rounded = self.created_transparent
            && !self.blocked
            && self.compositing_now != Compositing::NotComposited;
        if paints_rounded && wants_rounded(config) && !maximized {
            f32::from(config.effective_corner_radius())
        } else {
            0.0
        }
    }

    /// True while a transparent window has no compositor: every pixel must then be opaque, or
    /// it shows black.
    pub fn paints_opaque(&self) -> bool {
        self.created_transparent && self.compositing_now == Compositing::NotComposited
    }

    pub fn state(&self) -> SurfaceState {
        if !self.wgpu {
            SurfaceState::NeedsGpu
        } else if self.created_transparent {
            if self.blocked {
                SurfaceState::Blocked
            } else if self.compositing_now == Compositing::NotComposited {
                SurfaceState::CompositorOff
            } else {
                SurfaceState::Live
            }
        } else if self.compositing_now == Compositing::Composited {
            SurfaceState::AfterRestart
        } else {
            SurfaceState::NoCompositor
        }
    }

    fn publish(&self) {
        if self.os != Os::Other {
            PUBLISHED.store(self.state().encode(), Ordering::Relaxed);
        }
    }

    /// Whether and when the rounded corners setting takes effect in this session.
    pub fn support(config: &UiConfig) -> CornerSupport {
        Self::support_for(
            Os::current(),
            SurfaceState::decode(PUBLISHED.load(Ordering::Relaxed)),
            config,
        )
    }

    /// Extra line for the setting while the rounded window is temporarily square.
    pub fn note(config: &UiConfig) -> Option<&'static str> {
        let state = SurfaceState::decode(PUBLISHED.load(Ordering::Relaxed));
        Self::note_for(Os::current(), state, config)
    }

    fn support_for(os: Os, state: Option<SurfaceState>, config: &UiConfig) -> CornerSupport {
        if os == Os::Other {
            return CornerSupport::detect(config);
        }
        if config.title_bar == TitleBar::System {
            return CornerSupport::Unavailable(SYSTEM_FRAME_REASON);
        }
        match state {
            None => CornerSupport::detect(config),
            Some(SurfaceState::NeedsGpu) => CornerSupport::Unavailable(GPU_REASON),
            Some(SurfaceState::NoCompositor) => CornerSupport::Unavailable(COMPOSITOR_REASON),
            Some(SurfaceState::Blocked) => CornerSupport::Unavailable(DRIVER_REASON),
            Some(SurfaceState::Live | SurfaceState::CompositorOff) => CornerSupport::Live,
            Some(SurfaceState::AfterRestart) => CornerSupport::AfterRestart,
        }
    }

    fn note_for(os: Os, state: Option<SurfaceState>, config: &UiConfig) -> Option<&'static str> {
        let off = os == Os::Linux
            && config.title_bar == TitleBar::Themed
            && state == Some(SurfaceState::CompositorOff);
        off.then_some(COMPOSITOR_OFF_NOTE)
    }
}

fn wants_rounded(config: &UiConfig) -> bool {
    config.rounded_corners && config.title_bar == TitleBar::Themed
}

/// How far in from both edges a corner of `radius` stops cutting into a rectangle: any point at
/// least this far from both edges lies inside the rounded corner.
pub fn corner_inset(radius: f32) -> f32 {
    (radius * (1.0 - std::f32::consts::FRAC_1_SQRT_2)).ceil()
}

/// `theme` with a fully transparent window background, so only what the view paints shows. The
/// extended palette that default widget styles read is kept as it was.
pub fn clear_background(theme: &Theme) -> Theme {
    let extended = *theme.extended_palette();
    let palette = iced::theme::Palette {
        background: Color::TRANSPARENT,
        ..theme.palette()
    };
    Theme::custom_with_fn(theme.to_string(), palette, move |_| extended)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_COMPOSITING: [Compositing; 3] = [
        Compositing::Composited,
        Compositing::NotComposited,
        Compositing::Unknown,
    ];

    fn config(title_bar: TitleBar, rounded: bool) -> UiConfig {
        UiConfig {
            title_bar,
            rounded_corners: rounded,
            corner_radius: 12,
            ..UiConfig::default()
        }
    }

    fn themed() -> UiConfig {
        config(TitleBar::Themed, true)
    }

    fn surface(linux: bool, config: &UiConfig, wgpu: bool, c: Compositing) -> RoundedSurface {
        let os = if linux { Os::Linux } else { Os::Other };
        RoundedSurface::decide(os, config, wgpu, c, linux, false)
    }

    /// A Windows launch: DWM always composes, so only the GPU renderer and the setting matter.
    fn windows_surface(config: &UiConfig, wgpu: bool, glass: bool) -> RoundedSurface {
        RoundedSurface::decide(
            Os::Windows,
            config,
            wgpu,
            Compositing::Composited,
            false,
            glass,
        )
    }

    fn windows_live() -> RoundedSurface {
        let mut s = windows_surface(&themed(), true, false);
        s.on_main_opened(SurfaceAlpha::Composited);
        s
    }

    /// A Linux window created transparent and opened on a compositing surface.
    fn live() -> RoundedSurface {
        let mut s = surface(true, &themed(), true, Compositing::Composited);
        s.on_main_opened(SurfaceAlpha::Composited);
        s
    }

    /// A Linux window created opaque because no compositor ran at launch.
    fn opaque_launch(config: &UiConfig) -> RoundedSurface {
        let mut s = surface(true, config, true, Compositing::NotComposited);
        s.on_main_opened(SurfaceAlpha::Opaque);
        s
    }

    #[test]
    fn only_linux_with_the_option_the_themed_frame_wgpu_and_a_compositor_is_transparent() {
        for linux in [false, true] {
            for title_bar in [TitleBar::Themed, TitleBar::System] {
                for rounded in [false, true] {
                    for wgpu in [false, true] {
                        for c in ALL_COMPOSITING {
                            let cfg = config(title_bar, rounded);
                            let s = surface(linux, &cfg, wgpu, c);
                            let expected = linux
                                && title_bar == TitleBar::Themed
                                && rounded
                                && wgpu
                                && c == Compositing::Composited;
                            assert_eq!(
                                s.created_transparent(),
                                expected,
                                "{linux} {title_bar:?} {rounded} {wgpu} {c:?}"
                            );
                            let mut settings = window::Settings::default();
                            s.configure_window(&mut settings);
                            assert_eq!(settings.transparent, expected);
                            assert!(!settings.blur);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn configure_keeps_transparency_glass_asked_for() {
        let s = surface(
            true,
            &config(TitleBar::Themed, false),
            true,
            Compositing::Composited,
        );
        let mut settings = window::Settings {
            transparent: true,
            blur: true,
            ..window::Settings::default()
        };
        s.configure_window(&mut settings);
        assert!(settings.transparent);
        assert!(settings.blur);
    }

    #[test]
    fn the_watch_runs_only_on_x11_with_wgpu() {
        let cfg = themed();
        assert!(
            RoundedSurface::decide(Os::Linux, &cfg, true, Compositing::Composited, true, false)
                .watch
        );
        assert!(
            !RoundedSurface::decide(Os::Linux, &cfg, true, Compositing::Composited, false, false)
                .watch
        );
        assert!(
            !RoundedSurface::decide(Os::Linux, &cfg, false, Compositing::Composited, true, false)
                .watch
        );
    }

    #[test]
    fn the_radius_follows_the_setting_on_a_live_window() {
        let s = live();
        assert_eq!(s.radius(&themed(), false), 12.0);
        let mut big = themed();
        big.corner_radius = 99;
        assert_eq!(s.radius(&big, false), 24.0);
    }

    #[test]
    fn the_radius_is_zero_when_maximised_system_framed_off_or_blocked() {
        let s = live();
        assert_eq!(s.radius(&themed(), true), 0.0);
        assert_eq!(s.radius(&config(TitleBar::System, true), false), 0.0);
        assert_eq!(s.radius(&config(TitleBar::Themed, false), false), 0.0);

        let mut blocked = surface(true, &themed(), true, Compositing::Composited);
        blocked.on_main_opened(SurfaceAlpha::Opaque);
        assert_eq!(blocked.radius(&themed(), false), 0.0);
        assert_eq!(blocked.state(), SurfaceState::Blocked);

        let mut unknown = surface(true, &themed(), true, Compositing::Composited);
        unknown.on_main_opened(SurfaceAlpha::Unknown);
        assert_eq!(unknown.radius(&themed(), false), 0.0);
    }

    #[test]
    fn an_opaque_window_never_paints_rounded() {
        let s = opaque_launch(&themed());
        assert_eq!(s.radius(&themed(), false), 0.0);
        assert!(!s.paints_opaque());
        let other = surface(false, &themed(), true, Compositing::Composited);
        assert_eq!(other.radius(&themed(), false), 0.0);
    }

    #[test]
    fn windows_is_transparent_for_the_option_or_a_glass_window_with_wgpu() {
        for title_bar in [TitleBar::Themed, TitleBar::System] {
            for rounded in [false, true] {
                for wgpu in [false, true] {
                    for glass in [false, true] {
                        let cfg = config(title_bar, rounded);
                        let s = windows_surface(&cfg, wgpu, glass);
                        let wanted = title_bar == TitleBar::Themed && rounded;
                        assert_eq!(
                            s.created_transparent(),
                            wgpu && (wanted || glass),
                            "{title_bar:?} {rounded} {wgpu} {glass}"
                        );
                    }
                }
            }
        }
        assert!(!windows_surface(&themed(), true, false).watch);
    }

    #[test]
    fn windows_paints_rounded_and_square_when_off_or_maximised() {
        let s = windows_live();
        assert_eq!(s.state(), SurfaceState::Live);
        assert_eq!(s.radius(&themed(), false), 12.0);
        assert_eq!(s.radius(&themed(), true), 0.0);
        assert_eq!(s.radius(&config(TitleBar::Themed, false), false), 0.0);
        assert!(!s.paints_opaque());
        assert_eq!(
            RoundedSurface::support_for(Os::Windows, Some(s.state()), &themed()),
            CornerSupport::Live
        );
    }

    #[test]
    fn windows_turning_the_option_on_after_an_opaque_launch_asks_for_a_restart() {
        let off = config(TitleBar::Themed, false);
        let mut s = windows_surface(&off, true, false);
        assert_eq!(s.state(), SurfaceState::AfterRestart);
        assert_eq!(s.radius(&themed(), false), 0.0);
        assert_eq!(
            RoundedSurface::support_for(Os::Windows, Some(s.state()), &off),
            CornerSupport::AfterRestart
        );
        assert_eq!(s.on_config(&themed()), Some(RESTART_REASON));
        assert_eq!(s.on_config(&off), None, "turning off never asks");
    }

    #[test]
    fn windows_turning_the_option_on_in_a_glass_window_is_live() {
        let off = config(TitleBar::Themed, false);
        let mut s = windows_surface(&off, true, true);
        s.on_main_opened(SurfaceAlpha::Composited);
        assert_eq!(s.state(), SurfaceState::Live);
        assert_eq!(s.radius(&off, false), 0.0);
        assert_eq!(s.on_config(&themed()), None);
        assert_eq!(s.radius(&themed(), false), 12.0);
    }

    #[test]
    fn windows_turning_the_option_off_squares_the_window_without_a_restart() {
        let mut s = windows_live();
        let off = config(TitleBar::Themed, false);
        assert_eq!(s.on_config(&off), None);
        assert_eq!(s.radius(&off, false), 0.0);
        assert_eq!(s.state(), SurfaceState::Live);
        assert_eq!(s.on_config(&themed()), None);
        assert_eq!(s.radius(&themed(), false), 12.0);
    }

    #[test]
    fn windows_without_the_gpu_or_with_an_opaque_surface_is_unavailable() {
        let software = windows_surface(&themed(), false, false);
        assert_eq!(software.state(), SurfaceState::NeedsGpu);
        assert_eq!(
            RoundedSurface::support_for(Os::Windows, Some(software.state()), &themed()),
            CornerSupport::Unavailable(GPU_REASON)
        );
        let mut blocked = windows_surface(&themed(), true, false);
        blocked.on_main_opened(SurfaceAlpha::Opaque);
        assert_eq!(blocked.state(), SurfaceState::Blocked);
        assert_eq!(blocked.radius(&themed(), false), 0.0);
        assert_eq!(
            RoundedSurface::support_for(Os::Windows, Some(blocked.state()), &themed()),
            CornerSupport::Unavailable(DRIVER_REASON)
        );
    }

    #[test]
    fn corner_inset_lands_on_the_arc() {
        assert_eq!(corner_inset(4.0), 2.0);
        assert_eq!(corner_inset(12.0), 4.0);
        assert_eq!(corner_inset(24.0), 8.0);
        assert_eq!(corner_inset(0.0), 0.0);
    }

    #[test]
    fn a_transparent_window_follows_the_compositor_live() {
        let mut s = live();
        let cfg = themed();
        assert_eq!(
            s.on_compositing_changed(Compositing::NotComposited, &cfg),
            Transition::GoSquare
        );
        assert_eq!(s.radius(&cfg, false), 0.0);
        assert!(s.paints_opaque());
        assert_eq!(s.state(), SurfaceState::CompositorOff);

        assert_eq!(
            s.on_compositing_changed(Compositing::NotComposited, &cfg),
            Transition::None
        );
        assert_eq!(
            s.on_compositing_changed(Compositing::Composited, &cfg),
            Transition::GoRounded
        );
        assert_eq!(s.radius(&cfg, false), 12.0);
        assert!(!s.paints_opaque());
        assert_eq!(s.state(), SurfaceState::Live);

        for _ in 0..3 {
            assert_eq!(
                s.on_compositing_changed(Compositing::NotComposited, &cfg),
                Transition::GoSquare
            );
            assert_eq!(
                s.on_compositing_changed(Compositing::Composited, &cfg),
                Transition::GoRounded
            );
        }
    }

    #[test]
    fn a_transparent_window_with_the_option_off_still_follows_the_compositor() {
        let mut s = live();
        let off = config(TitleBar::Themed, false);
        assert_eq!(
            s.on_compositing_changed(Compositing::NotComposited, &off),
            Transition::GoSquare
        );
        assert!(s.paints_opaque());
    }

    #[test]
    fn a_blocked_window_ignores_the_compositor() {
        let mut s = surface(true, &themed(), true, Compositing::Composited);
        s.on_main_opened(SurfaceAlpha::Opaque);
        assert_eq!(
            s.on_compositing_changed(Compositing::NotComposited, &themed()),
            Transition::None
        );
        assert_eq!(
            s.on_compositing_changed(Compositing::Composited, &themed()),
            Transition::None
        );
    }

    #[test]
    fn a_compositor_appearing_after_an_opaque_launch_asks_for_a_restart_once_per_appearance() {
        let cfg = themed();
        let mut s = opaque_launch(&cfg);
        assert_eq!(
            s.on_compositing_changed(Compositing::Composited, &cfg),
            Transition::NeedsRestart
        );
        assert_eq!(s.state(), SurfaceState::AfterRestart);
        assert_eq!(
            s.on_compositing_changed(Compositing::Composited, &cfg),
            Transition::None
        );
        assert_eq!(
            s.on_compositing_changed(Compositing::NotComposited, &cfg),
            Transition::None
        );
        assert_eq!(s.state(), SurfaceState::NoCompositor);
        assert_eq!(
            s.on_compositing_changed(Compositing::Composited, &cfg),
            Transition::NeedsRestart
        );
    }

    #[test]
    fn no_restart_is_asked_without_the_option_the_themed_frame_or_wgpu() {
        for cfg in [
            config(TitleBar::Themed, false),
            config(TitleBar::System, true),
        ] {
            let mut s = opaque_launch(&cfg);
            assert_eq!(
                s.on_compositing_changed(Compositing::Composited, &cfg),
                Transition::None
            );
        }
        let mut software = surface(true, &themed(), false, Compositing::NotComposited);
        assert_eq!(
            software.on_compositing_changed(Compositing::Composited, &themed()),
            Transition::None
        );
        let mut windows = surface(false, &themed(), true, Compositing::NotComposited);
        assert_eq!(
            windows.on_compositing_changed(Compositing::Composited, &themed()),
            Transition::None
        );
    }

    #[test]
    fn unknown_never_changes_a_launched_window() {
        let mut s = live();
        assert_eq!(
            s.on_compositing_changed(Compositing::Unknown, &themed()),
            Transition::None
        );
        assert_eq!(s.state(), SurfaceState::Live);
        let mut opaque = opaque_launch(&themed());
        assert_eq!(
            opaque.on_compositing_changed(Compositing::Unknown, &themed()),
            Transition::None
        );
        assert_eq!(opaque.state(), SurfaceState::NoCompositor);
    }

    #[test]
    fn a_compositor_found_after_an_unknown_launch_offers_a_restart_without_prompting() {
        let cfg = themed();
        let mut s = surface(true, &cfg, true, Compositing::Unknown);
        assert_eq!(s.state(), SurfaceState::NoCompositor);
        assert_eq!(
            s.on_compositing_changed(Compositing::Composited, &cfg),
            Transition::None
        );
        assert_eq!(s.state(), SurfaceState::AfterRestart);
    }

    #[test]
    fn turning_the_option_on_asks_for_a_restart_only_when_a_new_window_would_show_it() {
        let off = config(TitleBar::Themed, false);
        let on = themed();

        let mut after = surface(true, &off, true, Compositing::Composited);
        assert_eq!(after.state(), SurfaceState::AfterRestart);
        assert_eq!(after.on_config(&on), Some(RESTART_REASON));
        assert_eq!(after.on_config(&on), None, "one request per change");
        assert_eq!(after.on_config(&off), None, "turning off never asks");
        assert_eq!(after.on_config(&on), Some(RESTART_REASON));

        let mut live = live();
        assert_eq!(live.on_config(&off), None);
        assert_eq!(live.on_config(&on), None);

        let mut no_compositor = surface(true, &off, true, Compositing::NotComposited);
        assert_eq!(no_compositor.on_config(&on), None);

        let mut software = surface(true, &off, false, Compositing::Composited);
        assert_eq!(software.on_config(&on), None);

        let mut windows = surface(false, &off, true, Compositing::Unknown);
        assert_eq!(windows.on_config(&on), None);
    }

    #[test]
    fn choosing_the_themed_frame_with_the_option_on_asks_for_a_restart() {
        let system = config(TitleBar::System, true);
        let mut s = surface(true, &system, true, Compositing::Composited);
        assert!(!s.created_transparent());
        assert_eq!(s.on_config(&themed()), Some(RESTART_REASON));
    }

    #[test]
    fn support_on_linux_follows_the_state() {
        let cfg = themed();
        let support = |state| RoundedSurface::support_for(Os::Linux, Some(state), &cfg);
        assert_eq!(
            support(SurfaceState::NeedsGpu),
            CornerSupport::Unavailable(GPU_REASON)
        );
        assert_eq!(
            support(SurfaceState::NoCompositor),
            CornerSupport::Unavailable(COMPOSITOR_REASON)
        );
        assert_eq!(
            support(SurfaceState::Blocked),
            CornerSupport::Unavailable(DRIVER_REASON)
        );
        assert_eq!(support(SurfaceState::Live), CornerSupport::Live);
        assert_eq!(support(SurfaceState::CompositorOff), CornerSupport::Live);
        assert_eq!(
            support(SurfaceState::AfterRestart),
            CornerSupport::AfterRestart
        );
        assert_eq!(
            RoundedSurface::support_for(
                Os::Linux,
                Some(SurfaceState::Live),
                &config(TitleBar::System, true)
            ),
            CornerSupport::Unavailable(SYSTEM_FRAME_REASON)
        );
    }

    #[test]
    fn only_a_square_live_window_carries_the_compositor_note() {
        let cfg = themed();
        for state in SurfaceState::ALL {
            let expected = (state == SurfaceState::CompositorOff).then_some(COMPOSITOR_OFF_NOTE);
            assert_eq!(
                RoundedSurface::note_for(Os::Linux, Some(state), &cfg),
                expected
            );
            assert_eq!(
                RoundedSurface::note_for(Os::Windows, Some(state), &cfg),
                None
            );
        }
    }

    #[test]
    fn other_platforms_report_the_native_support() {
        let cfg = themed();
        assert_eq!(
            RoundedSurface::support_for(Os::Other, Some(SurfaceState::NeedsGpu), &cfg),
            CornerSupport::detect(&cfg)
        );
    }

    #[test]
    fn each_launch_state_maps_to_its_support() {
        let cfg = themed();
        assert_eq!(live().state(), SurfaceState::Live);
        assert_eq!(
            surface(true, &cfg, false, Compositing::Composited).state(),
            SurfaceState::NeedsGpu
        );
        assert_eq!(
            surface(
                true,
                &config(TitleBar::Themed, false),
                true,
                Compositing::Composited
            )
            .state(),
            SurfaceState::AfterRestart
        );
        assert_eq!(opaque_launch(&cfg).state(), SurfaceState::NoCompositor);
    }

    #[test]
    fn the_state_round_trips_through_its_encoding() {
        for state in SurfaceState::ALL {
            assert_eq!(SurfaceState::decode(state.encode()), Some(state));
        }
        assert_eq!(SurfaceState::decode(0), None);
        assert_eq!(SurfaceState::decode(99), None);
    }

    #[test]
    fn clearing_the_background_keeps_everything_else() {
        let theme = crate::theme::Palette::default().to_theme();
        let cleared = clear_background(&theme);
        assert_eq!(cleared.palette().background, Color::TRANSPARENT);
        assert_eq!(cleared.palette().text, theme.palette().text);
        assert_eq!(cleared.extended_palette(), theme.extended_palette());
    }
}
