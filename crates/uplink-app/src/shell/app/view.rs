//! Rendering of the main window, widget windows and popups.

use iced::widget::{column, container, row, space, stack};
use iced::Size;

use super::*;
use crate::kit::focus_button::inert_when;
use crate::kit::modal;
use crate::kit::visibility_gate::VisibilityGate;
use crate::theme::Palette;

impl App {
    pub(super) fn view(&self, id: window::Id) -> Element<'_, Message> {
        frame_probe::timed(WorkKind::View, || self.view_untimed(id))
    }

    pub(super) fn view_untimed(&self, id: window::Id) -> Element<'_, Message> {
        let content = match self.windows.get(&id) {
            Some(WindowKind::Main) => self.view_main(),
            Some(WindowKind::Widget(widget)) => self
                .widgets
                .view(widget, &ViewCtx::new(&self.ctx))
                .map(Message::WidgetWindow),
            Some(WindowKind::Popup) => self.popup.view(id, self.ctx.palette()),
            None => space().into(),
        };
        // A menu that could not get its own window is drawn over its owner.
        match self.popup.overlay(id, self.ctx.palette()) {
            Some(menu) => stack![content, menu].into(),
            None => content,
        }
    }

    /// A hidden main window is still laid out after every message, so its page is built only
    /// while it shows; the gate keeps the widget tree (scroll offsets, cursors) in between.
    pub(super) fn view_main(&self) -> Element<'_, Message> {
        if !self.ctx.main_visible {
            return VisibilityGate::frozen().into();
        }
        self.main_page_builds.set(self.main_page_builds.get() + 1);
        VisibilityGate::live(self.build_main_page()).into()
    }

    fn build_main_page(&self) -> Element<'_, Message> {
        let mut ctx = ViewCtx::new(&self.ctx);
        ctx.palette = self.main_palette(ctx.palette);
        let p = ctx.palette;
        let radius = self.main_radius();

        let mut page = column![]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some(banner) = degraded::banner(&ctx.degraded, ctx.service_restarting, p) {
            page = page.push(banner);
        }
        if let Some(banner) = self.update_restart.banner(self.relaunching, p) {
            page = page.push(banner);
        }
        page = page.push(
            container(self.features.view(self.ctx.route, &ctx))
                .width(Length::Fill)
                .height(Length::Fill),
        );

        // Inside the page padding, so the dialog's backdrop stays clear of rounded corners.
        let page: Element<'_, Message> = match &self.restart_prompt {
            Some(prompt) => prompt.view(page, Message::RestartNow, Message::RestartLater, p),
            None => page.into(),
        };
        let body = row![
            self.sidebar.view(&ctx, self.features.footer(&ctx), radius),
            container(page)
                .padding(16)
                .width(Length::Fill)
                .height(Length::Fill),
        ];
        // A canvas cannot be clipped to a rounded shape, so the scene keeps clear of the bottom
        // corners instead.
        let inset = rounded_surface::corner_inset(radius);
        let scene = container(self.effects.view(p).map(Message::Effects))
            .padding(Padding {
                top: 0.0,
                right: inset,
                bottom: inset,
                left: inset,
            })
            .width(Length::Fill)
            .height(Length::Fill);
        let layered = stack![body].push_under(scene);
        let layered: Element<'_, Message> = if self.guidance_open && ctx.degraded.degraded {
            degraded::guidance_modal(
                layered.into(),
                &self.guidance,
                ctx.degraded.guidance_kind(),
                Message::GuidanceBlock,
                Message::Guidance(false),
                Palette {
                    scrim_radius: radius,
                    ..p
                },
            )
        } else {
            layered.into()
        };
        let framed = chrome::wrap_main_view(layered, &ctx, radius);
        // Dialogs start under the themed title bar, so the window can still be moved, minimised
        // and closed with the mouse, and end in its rounded bottom corners.
        let inset = chrome::title_bar_inset(ctx.config);
        ctx.palette.scrim_radius = radius;
        ctx.window_size = ctx
            .window_size
            .map(|size| Size::new(size.width, size.height - inset));
        // Outermost layer so toasts stay readable over modal backdrops.
        let toasts = self
            .ctx
            .toasts
            .view(p, &self.ctx.clock, inset)
            .map(Message::Toast);
        let dialog = match self.entity_flow.view(&ctx) {
            Some(dialog) => Some(dialog.map(Message::EntityFlow)),
            None => self.features.dialog(self.ctx.route, &ctx),
        };
        // Always the same three layers: the window under a dialog keeps its widget state, such as
        // scroll offsets, only while its place in the tree does not change. A void layer would be
        // dropped by `stack!`, so the empty one fills the window.
        let framed = inert_when(dialog.is_some(), framed);
        let dialog = container(dialog.unwrap_or_else(modal::blank))
            .padding(Padding::ZERO.top(inset))
            .width(Length::Fill)
            .height(Length::Fill);
        stack![framed, dialog, toasts].into()
    }
}
