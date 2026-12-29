//! Follows the interface scale: which one the screen has room for, and the main window's fit
//! after it changed. The widget runtime does the same for its own windows.

use uplink_host::widgets::desktop::platform_desktop_layer;

use super::*;
use crate::scale::{refit, AppScale, Scales};
use crate::widgets::window::{work_area, WorkArea};

impl App {
    /// Switches to the scale the saved setting and the screen allow. Cheap when nothing changed,
    /// so it runs after every message.
    pub(super) fn sync_scale(&mut self) -> Task<Message> {
        let app = AppScale::fitted(self.ctx.ui.interface_scale, self.ctx.screen, MAIN_MIN_SIZE);
        if app == self.ctx.app_scale {
            return Task::none();
        }
        let old = std::mem::replace(&mut self.ctx.app_scale, app);
        // The window keeps its pixels and reports no resize for that.
        if let Some(size) = self.ctx.window_size.get() {
            self.ctx
                .window_size
                .set(app.to_content(old.to_points(size)));
        }
        if !self.windows.contains_key(&self.main) {
            return Task::none();
        }
        let main = self.main;
        let read = window::position(main).then(move |position| {
            window::size(main).then(move |size| {
                window::scale_factor(main).then(move |scale| {
                    window::is_maximized(main).then(move |maximized| {
                        work_area(main, app).map(move |area| {
                            let sample = WindowSample {
                                position,
                                size: app.to_points(size),
                                scale,
                                maximized,
                            };
                            let area = area.filter(|a| a.origin_known).map(|a| a.rect);
                            Message::MainRefit(sample, area)
                        })
                    })
                })
            })
        });
        self.apply_main_min_size(main).chain(read)
    }

    /// Sets the main window's minimum again. A minimum set while running is in physical pixels,
    /// so it has to follow both scales.
    pub(super) fn apply_main_min_size(&self, id: window::Id) -> Task<Message> {
        if id != self.main || !self.windows.contains_key(&id) {
            return Task::none();
        }
        window::set_min_size(id, Some(MAIN_MIN_SIZE))
    }

    /// Grows the main window to its new minimum where needed and keeps it inside its monitor.
    pub(super) fn on_main_refit(
        &mut self,
        sample: &WindowSample,
        area: Option<iced::Rectangle>,
    ) -> Task<Message> {
        let app = self.ctx.app_scale;
        self.ctx.window_size.set(app.to_content(sample.size));
        let (Some(position), false) = (sample.position, sample.maximized) else {
            return Task::none();
        };
        // Only Windows tells a work area; elsewhere the bounds of the window's display do.
        let area = area.or_else(|| {
            let scales = Scales::new(sample.scale, app);
            let window = scales.physical_rect(position, app.to_content(sample.size));
            let displays = platform_desktop_layer().displays();
            WorkArea::of_display(&displays, window, sample.scale).map(|a| a.rect)
        });
        let Some(area) = area else {
            return Task::none();
        };
        let before = self
            .ctx
            .ui
            .main_window()
            .map_or(sample.size, |g| Size::new(g.width, g.height));
        let min = app.to_points(MAIN_MIN_SIZE);
        let (target, size) = refit(position, before, sample.size, min, area);
        let mut steps = Task::none();
        if size != sample.size {
            self.ctx.window_size.set(app.to_content(size));
            steps = window::resize(self.main, app.to_content(size));
        }
        if target != position {
            steps = steps.chain(window::move_to(self.main, target));
        }
        steps
    }

    /// Asks for the work area of the main window's monitor, which limits the offered scales.
    pub(super) fn measure_screen(&self) -> Task<Message> {
        work_area(self.main, self.ctx.app_scale)
            .map(|area| Message::ScreenMeasured(area.map(|a| a.rect.size())))
    }
}
