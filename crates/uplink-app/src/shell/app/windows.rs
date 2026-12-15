//! Window geometry persistence and window open, close and visibility handling.

use super::*;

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
        window::position(main).then(move |position| {
            window::size(main).then(move |size| {
                window::scale_factor(main).then(move |scale| {
                    window::is_maximized(main).map(move |maximized| {
                        Message::GeometrySampled(WindowSample {
                            position,
                            size,
                            scale,
                            maximized,
                        })
                    })
                })
            })
        })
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

    pub(super) fn show_main(&mut self) -> Task<Message> {
        if !self.windows.contains_key(&self.main) {
            return self.reopen_main();
        }
        self.ctx.main_visible = true;
        Task::batch([
            window::set_mode(self.main, window::Mode::Windowed),
            window::minimize(self.main, false),
            window::gain_focus(self.main),
        ])
    }

    pub(super) fn hide_main(&mut self) -> Task<Message> {
        self.hide_main_with(HideStrategy::current())
    }

    pub(super) fn hide_main_with(&mut self, strategy: HideStrategy) -> Task<Message> {
        self.ctx.main_visible = false;
        match strategy {
            HideStrategy::SetHidden => window::set_mode(self.main, window::Mode::Hidden),
            HideStrategy::CloseWindow => {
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

    /// Opens a replacement for a main window that was closed to hide it, with the stored
    /// geometry and the launch-time transparency and blur settings.
    fn reopen_main(&mut self) -> Task<Message> {
        let settings = main_window_settings(&self.ctx, &self.glass, &self.rounded);
        let (main, open) = window::open(settings);
        frame_probe::register_main(main);
        crate::motion::set_main_window(main);
        self.main = main;
        self.windows.insert(main, WindowKind::Main);
        self.main_reopening = true;
        open.map(Message::WindowOpened)
    }

    pub(super) fn on_window_opened(&mut self, id: window::Id) -> Task<Message> {
        if id != self.main {
            return Task::none();
        }
        if std::mem::take(&mut self.main_reopening) {
            let shape =
                chrome::on_main_opened(&mut self.ctx, id, self.rounded.created_transparent());
            return Task::batch([shape, self.show_main()]);
        }
        if self.relaunching != Relaunching::Idle {
            self.held_start.main_opened = true;
            return Task::none();
        }
        // The plan depends on whether a tray exists, so it has to be attempted first.
        tray::ensure_created(&mut self.ctx);
        let alpha = SurfaceAlphaProbe::observed();
        let glass = self.glass.on_main_opened(id, alpha).map(Message::Glass);
        self.rounded.on_main_opened(alpha);
        let chrome = chrome::on_main_opened(&mut self.ctx, id, self.rounded.created_transparent());
        let opened = Task::batch([glass, chrome]);
        if startup::plan(&self.ctx).show_main {
            return Task::batch([opened, self.show_main()]);
        }
        opened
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
