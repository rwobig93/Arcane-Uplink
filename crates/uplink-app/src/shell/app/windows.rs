//! Window geometry persistence and window open, close and visibility handling.

use super::*;
use crate::platform::wayland_activation;

/// How long a new main window may take to get the focus. A request to show it again within that
/// time must not replace it, or a double click would close the window it has just opened.
const FOCUS_SETTLE: Duration = Duration::from_secs(2);

/// What is known about the focus of the main window, kept on native Wayland only.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct MainFocus {
    pub(super) focused: bool,
    /// When the window reported open; `None` until then.
    pub(super) opened_at: Option<Instant>,
}

impl MainFocus {
    fn on_opened(&mut self, now: Instant) {
        self.opened_at.get_or_insert(now);
    }

    fn place(self, now: Instant) -> Place {
        match self.opened_at {
            _ if self.focused => Place::Focused,
            Some(at) if now.saturating_duration_since(at) >= FOCUS_SETTLE => Place::Unfocused,
            _ => Place::Opening,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Closed,
    /// Asked for or just opened, so it may still get the focus by itself.
    Opening,
    Focused,
    Unfocused,
}

/// How a request to show the main window is met.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reveal {
    Open,
    /// Unhide, restore and focus the window directly.
    Raise,
    Nothing,
    /// Have the compositor raise it.
    Activate(ActivationToken),
    /// Close it and open a new one.
    Replace,
}

impl Reveal {
    pub(super) fn choose(
        strategy: HideStrategy,
        place: Place,
        token: Option<ActivationToken>,
    ) -> Self {
        match (strategy, place, token) {
            (_, Place::Closed, _) => Self::Open,
            (HideStrategy::SetHidden, _, _) => Self::Raise,
            (HideStrategy::CloseWindow, Place::Focused, _) => Self::Nothing,
            (HideStrategy::CloseWindow, _, Some(token)) => Self::Activate(token),
            (HideStrategy::CloseWindow, Place::Opening, None) => Self::Nothing,
            (HideStrategy::CloseWindow, Place::Unfocused, None) => Self::Replace,
        }
    }
}

impl App {
    /// Restarts the quiet timer; geometry is only read once the window stops moving.
    pub(super) fn on_geometry_changed(&mut self, id: window::Id) -> Task<Message> {
        if id != self.main || !self.ctx.main_visible {
            return Task::none();
        }
        self.geometry_generation += 1;
        let generation = self.geometry_generation;
        Task::perform(tokio::time::sleep(GEOMETRY_SETTLE), move |()| {
            Message::GeometrySettled(generation)
        })
    }

    /// Reads the live geometry. Events also report the maximised size and the minimised
    /// sentinel, so the window itself is asked for the state to save.
    pub(super) fn on_geometry_settled(&mut self, generation: u64) -> Task<Message> {
        if generation != self.geometry_generation || !self.ctx.main_visible {
            return Task::none();
        }
        let main = self.main;
        let app = self.ctx.app_scale;
        let sample = window::position(main).then(move |position| {
            window::size(main).then(move |size| {
                window::scale_factor(main).then(move |scale| {
                    window::is_maximized(main).map(move |maximized| {
                        Message::GeometrySampled(WindowSample {
                            position,
                            size: app.to_points(size),
                            scale,
                            maximized,
                        })
                    })
                })
            })
        });
        // It may have moved to another monitor.
        Task::batch([sample, self.measure_screen()])
    }

    pub(super) fn on_geometry_sampled(&mut self, sample: &WindowSample) {
        if !self.ctx.main_visible {
            return;
        }
        let previous = self.ctx.ui.main_window();
        if let Some(geometry) = WindowGeometry::record(previous.as_ref(), sample) {
            self.ctx
                .set_ui_state(keys::MAIN_WINDOW, Some(geometry), None);
        }
    }

    /// Shows the main window and brings it to the front. `token` is the activation token of the
    /// click that asked for it.
    pub(super) fn show_main(&mut self, token: Option<ActivationToken>) -> Task<Message> {
        let place = if self.windows.contains_key(&self.main) {
            self.main_focus.place(Instant::now())
        } else {
            Place::Closed
        };
        match Reveal::choose(self.session.hide, place, token) {
            Reveal::Open => self.reopen_main(),
            Reveal::Raise => self.reveal_main(),
            Reveal::Nothing => {
                self.ctx.main_visible = true;
                Task::none()
            }
            Reveal::Activate(token) => {
                self.ctx.main_visible = true;
                self.activate_main(token)
            }
            Reveal::Replace => self.replace_main(),
        }
    }

    /// Shows the open main window where the app may raise it itself.
    fn reveal_main(&mut self) -> Task<Message> {
        self.ctx.main_visible = true;
        Task::batch([
            window::set_mode(self.main, window::Mode::Windowed),
            window::minimize(self.main, false),
            window::gain_focus(self.main),
        ])
    }

    fn activate_main(&self, token: ActivationToken) -> Task<Message> {
        let main = self.main;
        window::run(main, move |window| {
            wayland_activation::activate(window, &token)
        })
        .then(move |sent| match sent {
            Ok(()) => {
                HostLog::record(format_args!("window: asked the desktop to raise it"));
                Task::none()
            }
            Err(error) => {
                HostLog::record(format_args!("window: cannot ask to raise it ({error})"));
                Task::done(Message::MainNotRaised(main))
            }
        })
    }

    /// Falls back to replacing the window, unless it was closed, replaced or focused meanwhile.
    pub(super) fn on_main_not_raised(&mut self, id: window::Id) -> Task<Message> {
        if id == self.main && self.windows.contains_key(&id) {
            self.show_main(None)
        } else {
            Task::none()
        }
    }

    /// Closes the open main window and opens a new one, which the desktop puts in front. The
    /// scroll positions and the place on the desktop are lost.
    fn replace_main(&mut self) -> Task<Message> {
        HostLog::record(format_args!(
            "window: reopening it to bring it to the front"
        ));
        let close = self.hide_main();
        let open = self.reopen_main();
        // Replaced rather than hidden, so nothing that follows the visibility may react.
        self.ctx.main_visible = true;
        close.chain(open)
    }

    pub(super) fn on_main_focus(&mut self, id: window::Id, focused: bool) {
        if id == self.main {
            self.main_focus.focused = focused;
        }
    }

    pub(super) fn hide_main(&mut self) -> Task<Message> {
        self.hide_main_with(self.session.hide)
    }

    pub(super) fn hide_main_with(&mut self, strategy: HideStrategy) -> Task<Message> {
        self.ctx.main_visible = false;
        match strategy {
            HideStrategy::SetHidden => window::set_mode(self.main, window::Mode::Hidden),
            HideStrategy::CloseWindow => {
                self.main_focus = MainFocus::default();
                // Forgetting the window first keeps its close event from reading as the user
                // closing the app.
                if self.windows.remove(&self.main).is_some() {
                    window::close(self.main)
                } else {
                    Task::none()
                }
            }
        }
    }

    /// Opens the main window when there is none, because it was closed to hide it or a hidden
    /// start never opened it, with the stored geometry and the launch-time transparency and blur
    /// settings.
    fn reopen_main(&mut self) -> Task<Message> {
        let settings = main_window_settings(&self.ctx, &self.glass, &self.rounded);
        let (main, open) = window::open(settings);
        frame_probe::register_main(main);
        crate::motion::set_main_window(main);
        self.main = main;
        self.windows.insert(main, WindowKind::Main);
        self.main_reopening = true;
        self.main_focus = MainFocus::default();
        open.map(Message::WindowOpened)
    }

    pub(super) fn on_window_opened(&mut self, id: window::Id) -> Task<Message> {
        if !self.windows.contains_key(&id) {
            // Hidden again before it opened, when there was no window to close yet.
            return window::close(id);
        }
        if id != self.main {
            return Task::none();
        }
        self.main_focus.on_opened(Instant::now());
        if std::mem::take(&mut self.main_reopening) {
            return Task::batch([self.prepare_main(id), self.reveal_main()]);
        }
        if self.relaunching != Relaunching::Idle {
            self.held_start.main_opened = true;
            return Task::none();
        }
        // The plan depends on whether a tray exists, so it has to be attempted first.
        (self.session.create_tray)(&mut self.ctx);
        let opened = self.prepare_main(id);
        if startup::plan(&self.ctx).show_main {
            return Task::batch([opened, self.reveal_main()]);
        }
        opened
    }

    /// Fits a newly opened main window. Glass and rounded corners take the surface alpha from
    /// the first one only: every later window gets the same alpha mode.
    fn prepare_main(&mut self, id: window::Id) -> Task<Message> {
        let glass = if std::mem::replace(&mut self.main_surface_confirmed, true) {
            Task::none()
        } else {
            let alpha = SurfaceAlphaProbe::observed();
            self.rounded.on_main_opened(alpha);
            self.glass.on_main_opened(id, alpha).map(Message::Glass)
        };
        let chrome = chrome::on_main_opened(&mut self.ctx, id, self.rounded.created_transparent());
        Task::batch([glass, chrome, self.measure_screen()])
    }

    pub(super) fn on_window_closed(&mut self, id: window::Id) -> Task<Message> {
        let kind = self.windows.remove(&id);
        let popup = self.popup.on_window_closed(id);
        if kind == Some(WindowKind::Main) {
            return self.shutdown();
        }
        popup
    }

    pub(super) fn on_close_requested(&mut self, id: window::Id) -> Task<Message> {
        match self.windows.get(&id) {
            Some(WindowKind::Main) => match startup::on_close_requested(&mut self.ctx) {
                CloseDecision::Exit => self.shutdown(),
                CloseDecision::HideToTray => self.hide_main(),
            },
            _ => window::close(id),
        }
    }
}
