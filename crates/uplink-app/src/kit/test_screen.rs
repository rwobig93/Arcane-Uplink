//! Drives views the way the iced runtime does, overlays included: build, feed events, move focus
//! and rebuild on the same widget state.

use std::time::Instant;

use iced::advanced::widget::operation::{Focusable, Outcome, Scrollable};
use iced::advanced::widget::{Id, Operation};
use iced::advanced::{clipboard, mouse};
use iced::event::Status;
use iced::keyboard::key::{Named, NativeCode, Physical};
use iced::keyboard::{self, Key, Location, Modifiers};
use iced::{window, Element, Event, Point, Rectangle, Size, Theme, Vector};
use iced_runtime::user_interface::{Cache, UserInterface};

use crate::kit::focus_button::move_focus;
use crate::kit::modal::test_layout::Layouter;

pub(crate) fn key_press(key: Named, repeat: bool) -> Event {
    Event::Keyboard(keyboard::Event::KeyPressed {
        key: Key::Named(key),
        modified_key: Key::Named(key),
        physical_key: Physical::Unidentified(NativeCode::Unidentified),
        location: Location::Standard,
        modifiers: Modifiers::empty(),
        text: None,
        repeat,
    })
}

pub(crate) fn key_release(key: Named) -> Event {
    Event::Keyboard(keyboard::Event::KeyReleased {
        key: Key::Named(key),
        modified_key: Key::Named(key),
        physical_key: Physical::Unidentified(NativeCode::Unidentified),
        location: Location::Standard,
        modifiers: Modifiers::empty(),
    })
}

/// What a widget tree reports to operations.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Survey {
    /// Bounds of every widget that takes focus, in traversal order.
    pub(crate) stops: Vec<Rectangle>,
    /// Positions in `stops` of the focused ones.
    pub(crate) focused: Vec<usize>,
    /// Vertical offset of every scrollable.
    pub(crate) scrolled: Vec<f32>,
}

impl Operation for Survey {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.focused.push(self.stops.len());
        }
        self.stops.push(bounds);
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        translation: Vector,
        _: &mut dyn Scrollable,
    ) {
        self.scrolled.push(translation.y);
    }
}

/// A window that outlives the views shown in it.
pub(crate) struct Screen {
    layouter: Layouter,
    cache: Option<Cache>,
    size: Size,
    pub(crate) cursor: mouse::Cursor,
}

impl Screen {
    pub(crate) fn new(width: f32, height: f32) -> Self {
        Self {
            layouter: Layouter::new(),
            cache: Some(Cache::new()),
            size: Size::new(width, height),
            cursor: mouse::Cursor::Unavailable,
        }
    }

    fn with<'a, M, T>(
        &mut self,
        view: Element<'a, M>,
        act: impl FnOnce(
            &mut UserInterface<'a, M, Theme, iced::Renderer>,
            &mut iced::Renderer,
            mouse::Cursor,
        ) -> T,
    ) -> T {
        let renderer = &mut self.layouter.0;
        let cache = self.cache.take().expect("one view at a time");
        let mut ui = UserInterface::build(view, self.size, cache, renderer);
        let out = act(&mut ui, renderer, self.cursor);
        self.cache = Some(ui.into_cache());
        out
    }

    /// Sends one event, then the redraw that follows it, and returns whether the event was used
    /// and the messages it published.
    pub(crate) fn send<M>(&mut self, view: Element<'_, M>, event: Event) -> (Status, Vec<M>) {
        self.with(view, |ui, renderer, cursor| {
            let mut messages = Vec::new();
            let mut clipboard = clipboard::Null;
            let (_, statuses) =
                ui.update(&[event], cursor, renderer, &mut clipboard, &mut messages);
            let redraw = Event::Window(window::Event::RedrawRequested(Instant::now()));
            let _ = ui.update(&[redraw], cursor, renderer, &mut clipboard, &mut messages);
            ui.draw(
                renderer,
                &Theme::Dark,
                &iced::advanced::renderer::Style::default(),
                cursor,
            );
            (statuses[0], messages)
        })
    }

    pub(crate) fn press<M>(&mut self, view: Element<'_, M>, key: Named) -> (Status, Vec<M>) {
        self.send(view, key_press(key, false))
    }

    pub(crate) fn click<M>(&mut self, view: Element<'_, M>, at: Point) -> (Status, Vec<M>) {
        self.cursor = mouse::Cursor::Available(at);
        self.send(
            view,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        )
    }

    pub(crate) fn operate<M>(&mut self, view: Element<'_, M>, operation: impl Operation + 'static) {
        self.with(view, |ui, renderer, _| {
            let mut current: Box<dyn Operation> = Box::new(operation);
            loop {
                ui.operate(renderer, current.as_mut());
                match current.finish() {
                    Outcome::Chain(next) => current = next,
                    Outcome::None | Outcome::Some(()) => break,
                }
            }
        });
    }

    /// Tab, or Shift+Tab when `backwards`.
    pub(crate) fn tab<M>(&mut self, view: Element<'_, M>, backwards: bool) {
        self.operate(view, move_focus::<()>(backwards));
    }

    pub(crate) fn survey<M>(&mut self, view: Element<'_, M>) -> Survey {
        self.with(view, |ui, renderer, _| {
            let mut survey = Survey::default();
            ui.operate(renderer, &mut survey);
            survey
        })
    }
}
