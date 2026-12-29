//! Widgets page: add, configure, open, close and remove desktop widgets.
//!
//! Every change goes through the host widget manager, which persists it to `widgets.json` and
//! queues the window calls the widget runtime applies; the page re-reads the manager's overview
//! whenever its revision moves.

mod model;
mod view;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use iced::event::{self, Event};
use iced::{keyboard, mouse, Color, Element, Subscription, Task};
use tokio::sync::broadcast::error::TryRecvError;
use tokio::sync::broadcast::Receiver;
use uplink_host::hostlog::HostLog;
use uplink_host::widgets::{DisplayInfo, WidgetFeed, WidgetMode, WidgetsOverview};

use self::model::{new_widget, TileEditor};
use crate::client::Failure;
use crate::features::Route;
use crate::kit::action_dialog::ConfirmDialog;
use crate::kit::collapsible::UiStateToggle;
use crate::kit::color_picker::{ColorPickerEvent, ColorPickerOutput, ColorPickerState};
use crate::kit::modal;
use crate::motion::Animate;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::widgets::bodies::memory_grid::MemorySettings;
use crate::widgets::bodies::TilePreview;
use crate::widgets::kind::WidgetKind;
use crate::widgets::lib::example_snapshot::example_snapshot_for_tile;
use crate::widgets::lib::feed::{FeedFrame, FeedState};
use crate::widgets::lib::tiles::{build_tiles, ChartScale};

/// How often the page looks for changes made elsewhere (a window closed by its own button,
/// the tray's hide toggle) and for new feed frames.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Rows start collapsed so the list stays short; the header keeps Open/Close and Remove.
const ROW_DEFAULT_OPEN: bool = false;

/// The persisted open-state key of a widget's row.
fn row_key(id: &str) -> String {
    format!("widgets.row.{id}")
}

/// One edit of a widget's tile selection.
#[derive(Debug, Clone, PartialEq)]
pub enum TileEdit {
    Toggle(String),
    MoveBy(String, isize),
    Scale(ChartScale),
    /// Steps a temperature bound by whole degrees: `(upper, delta)`.
    TempBound(bool, i32),
    /// An item's colour; `None` returns it to its group colour.
    Color(String, Option<Color>),
    /// Switches one interface pill of the aggregate network tiles; the last one on stays on.
    NetworkInterface(String),
    /// Switches network graphs between automatic and zero-to-link-maximum scaling.
    NetworkAbsolute(bool),
}

#[derive(Debug, Clone)]
pub enum Message {
    Poll,
    PickKind(WidgetKind),
    PickMode(WidgetMode),
    Add,
    SetOpen(String, bool),
    SetMode(String, WidgetMode),
    SetClickThrough(String, bool),
    SetSmoothAnimations(String, bool),
    /// A legend switch of a memory grid: `(widget, settings key, on)`.
    MemorySwitch(String, &'static str, bool),
    /// The display a docked widget spans; `None` for the main display.
    SetMonitor(String, Option<String>),
    /// Edits the draft name of a widget's rename field.
    NameInput(String, String),
    /// Saves the draft name; a blank draft restores the default label.
    SaveName(String),
    /// Drops the custom name and the draft.
    ResetName(String),
    /// Removes a widget, asking first when it has items or changed settings.
    Remove(String),
    ConfirmRemove,
    CancelRemove,
    /// Expands or collapses a widget's row.
    Row(UiStateToggle),
    KeepOpen(bool),
    /// Runs the app through XWayland on a Wayland session; applies after a restart.
    UseXWayland(bool),
    /// Expands or collapses a widget's tile editor.
    ToggleTiles(String),
    Tiles(String, TileEdit),
    /// Pointer press on a tile's grip: `(widget, tile)`.
    DragStart(String, String),
    /// The pointer entered a tile row of the widget.
    DragOver(String, String),
    /// Pointer released anywhere; drops on the row last entered.
    DragEnd,
    /// Opens the colour picker under an item row, or closes it when already open there:
    /// `(widget, tile)`.
    ToggleColorPicker(String, String),
    /// A control of the open colour picker.
    ColorPicker(ColorPickerEvent),
    CloseColorPicker,
}

/// The colour picker open under one item row.
#[derive(Debug, Clone, PartialEq)]
struct OpenColorPicker {
    widget: String,
    tile: String,
    picker: ColorPickerState,
}

/// A tile being dragged within one widget's list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Drag {
    widget: String,
    tile: String,
    over: Option<String>,
}

#[derive(Debug)]
pub struct State {
    overview: WidgetsOverview,
    revision: u64,
    /// Displays a docked widget can span, read with the overview.
    displays: Vec<DisplayInfo>,
    add_kind: WidgetKind,
    add_mode: WidgetMode,
    error: Option<String>,
    expanded: HashSet<String>,
    drag: Option<Drag>,
    color_picker: Option<OpenColorPicker>,
    /// The widget a removal confirmation is open for.
    pending_remove: Option<String>,
    /// Unsaved text of each widget's rename field.
    name_drafts: HashMap<String, String>,
    feed: FeedState,
    frames: Receiver<WidgetFeed>,
    /// Per widget, one preview per selected tile (`None` where the example data has no such
    /// tile, e.g. GPU tiles), in selection order.
    previews: HashMap<String, Vec<Option<TilePreview>>>,
}

impl State {
    /// A removal confirmation or a widget name that is not saved.
    pub fn blocks_restart(&self) -> bool {
        self.pending_remove.is_some()
            || self.name_drafts.iter().any(|(id, draft)| {
                self.overview
                    .widgets
                    .iter()
                    .any(|w| &w.id == id && w.name.as_deref().unwrap_or_default() != draft)
            })
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let (replay, frames) = ctx.feed_hub.subscribe();
        let mut feed = FeedState::default();
        for frame in replay {
            feed.reduce_replay(&FeedFrame::decode(frame));
        }
        let mut state = Self {
            overview: ctx.widgets.manager().overview(),
            displays: ctx.widgets.desktop().displays(),
            revision: ctx.widgets.revision(),
            add_kind: WidgetKind::ALL[0],
            add_mode: WidgetMode::AlwaysOnTop,
            error: None,
            expanded: HashSet::new(),
            drag: None,
            color_picker: None,
            pending_remove: None,
            name_drafts: HashMap::new(),
            feed,
            frames,
            previews: HashMap::new(),
        };
        if !model::ModeChoices(&state.overview.modes).is_available(state.add_mode) {
            state.add_mode = WidgetMode::Window;
        }
        state.rebuild_previews(ctx);
        state
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Poll => {
                self.drain_feed();
                if ctx.widgets.revision() != self.revision {
                    self.refresh(ctx);
                }
            }
            Message::PickKind(kind) => self.add_kind = kind,
            Message::PickMode(mode) => {
                if model::ModeChoices(&self.overview.modes).is_available(mode) {
                    self.add_mode = mode;
                }
            }
            Message::Add => {
                let request = new_widget(self.add_kind, self.add_mode);
                let result = ctx.widgets.manager().add(request).map(|_| ());
                self.finish(result, ctx);
            }
            Message::SetOpen(id, open) => {
                let result = ctx.widgets.manager().set_open(&id, open).map(|_| ());
                self.finish(result, ctx);
            }
            Message::SetMode(id, mode) => {
                if model::ModeChoices(&self.overview.modes).is_available(mode) {
                    let result = ctx.widgets.manager().set_mode(&id, mode).map(|_| ());
                    self.finish(result, ctx);
                }
            }
            Message::SetClickThrough(id, enabled) => {
                let result = ctx
                    .widgets
                    .manager()
                    .set_click_through(&id, enabled)
                    .map(|_| ());
                self.finish(result, ctx);
            }
            Message::SetSmoothAnimations(id, enabled) => {
                let result = ctx
                    .widgets
                    .manager()
                    .set_smooth_animations(&id, enabled)
                    .map(|_| ());
                self.finish(result, ctx);
            }
            Message::MemorySwitch(id, key, on) => {
                let stored = self.overview.widgets.iter().find(|w| w.id == id);
                if let Some(widget) = stored {
                    let settings = MemorySettings::switched(&widget.settings, key, on);
                    let result = ctx
                        .widgets
                        .manager()
                        .set_settings(&id, settings)
                        .map(|_| ());
                    self.finish(result, ctx);
                }
            }
            Message::SetMonitor(id, monitor) => {
                let result = ctx.widgets.manager().set_monitor(&id, monitor).map(|_| ());
                self.finish(result, ctx);
            }
            Message::NameInput(id, text) => {
                self.name_drafts.insert(id, text);
            }
            Message::SaveName(id) => {
                let Some(draft) = self.name_drafts.get(&id) else {
                    return Task::none();
                };
                if view::name_error(draft).is_some() {
                    return Task::none();
                }
                let result = ctx
                    .widgets
                    .manager()
                    .set_name(&id, Some(draft.clone()))
                    .map(|_| ());
                if result.is_ok() {
                    self.name_drafts.remove(&id);
                }
                self.finish(result, ctx);
            }
            Message::ResetName(id) => {
                let result = ctx.widgets.manager().set_name(&id, None).map(|_| ());
                if result.is_ok() {
                    self.name_drafts.remove(&id);
                }
                self.finish(result, ctx);
            }
            Message::Remove(id) => {
                if self.needs_confirmation(&id) {
                    self.pending_remove = Some(id);
                    return ConfirmDialog::focus_cancel();
                }
                self.remove(&id, ctx);
            }
            Message::ConfirmRemove => {
                if let Some(id) = self.pending_remove.take() {
                    self.remove(&id, ctx);
                }
            }
            Message::CancelRemove => self.pending_remove = None,
            Message::Row(toggle) => UiStateToggle::apply(ctx, &toggle, ROW_DEFAULT_OPEN),
            Message::KeepOpen(enabled) => {
                ctx.widgets.manager().set_keep_open(enabled);
                self.finish(Ok(()), ctx);
            }
            Message::UseXWayland(enabled) => ctx.update_config(|c| c.use_xwayland = enabled),
            Message::ToggleTiles(id) => {
                if self.expanded.remove(&id) {
                    self.color_picker.take_if(|open| open.widget == id);
                } else {
                    self.expanded.insert(id);
                }
            }
            Message::Tiles(id, edit) => self.edit_tiles(&id, &edit, ctx),
            Message::DragStart(widget, tile) => {
                self.drag = Some(Drag {
                    widget,
                    tile,
                    over: None,
                });
            }
            Message::DragOver(widget, tile) => {
                if let Some(drag) = self.drag.as_mut().filter(|drag| drag.widget == widget) {
                    drag.over = Some(tile);
                }
            }
            Message::DragEnd => {
                if let Some(drag) = self.drag.take() {
                    self.drop_tile(&drag, ctx);
                }
            }
            Message::ToggleColorPicker(widget, tile) => {
                self.toggle_color_picker(widget, tile, ctx);
            }
            Message::ColorPicker(event) => self.color_picker_event(event, ctx),
            Message::CloseColorPicker => self.color_picker = None,
        }
        Task::none()
    }

    /// Whether removing the widget would lose something the user can have set up.
    fn needs_confirmation(&self, id: &str) -> bool {
        let Some(widget) = self.overview.widgets.iter().find(|w| w.id == id) else {
            return false;
        };
        let Some(kind) = WidgetKind::from_id(&widget.kind) else {
            return true;
        };
        widget.name.is_some()
            || widget.click_through
            || !widget.smooth_animations
            || widget.monitor.is_some()
            || widget.settings != kind.default_settings()
            || self
                .editor_for(id)
                .is_some_and(|(_, editor)| !editor.selected.is_empty())
    }

    fn remove_dialog(&self) -> Option<ConfirmDialog> {
        let id = self.pending_remove.as_ref()?;
        let (index, widget) = self
            .overview
            .widgets
            .iter()
            .enumerate()
            .find(|(_, w)| &w.id == id)?;
        let mut dialog = ConfirmDialog::new(
            format!("Remove {}?", model::widget_label(widget, index)),
            "Remove widget",
        );
        dialog
            .lines
            .push("Its items and settings are removed with it.".to_owned());
        Some(dialog)
    }

    fn remove(&mut self, id: &str, ctx: &mut AppCtx) {
        HostLog::record(format_args!("widget: remove of '{id}' requested"));
        let result = ctx.widgets.manager().remove(id);
        if result.is_ok() {
            self.expanded.remove(id);
            let closed = UiStateToggle {
                key: row_key(id),
                open: ROW_DEFAULT_OPEN,
            };
            UiStateToggle::apply(ctx, &closed, ROW_DEFAULT_OPEN);
        }
        self.finish(result, ctx);
    }

    fn toggle_color_picker(&mut self, widget: String, tile: String, ctx: &AppCtx) {
        if self
            .color_picker
            .take_if(|open| open.widget == widget && open.tile == tile)
            .is_some()
        {
            return;
        }
        let Some((_, editor)) = self.editor_for(&widget) else {
            return;
        };
        let color = editor.effective_color(&tile, &ctx.palette());
        self.color_picker = Some(OpenColorPicker {
            widget,
            tile,
            picker: ColorPickerState::new(color),
        });
    }

    /// A settled choice is saved; a slider still being dragged only recolours the preview.
    fn color_picker_event(&mut self, event: ColorPickerEvent, ctx: &mut AppCtx) {
        let Some(open) = self.color_picker.as_mut() else {
            return;
        };
        let Some(output) = open.picker.update(event) else {
            return;
        };
        let (widget, tile) = (open.widget.clone(), open.tile.clone());
        match output {
            ColorPickerOutput::Dragging(color) => {
                let index = self
                    .editor_for(&widget)
                    .and_then(|(_, editor)| editor.selected.iter().position(|id| *id == tile));
                let preview = index
                    .and_then(|index| self.previews.get_mut(&widget)?.get_mut(index)?.as_mut());
                if let Some(preview) = preview {
                    preview.set_color(Some(color), &ctx.clock);
                }
            }
            ColorPickerOutput::Changed(color) => {
                self.edit_tiles(&widget, &TileEdit::Color(tile, Some(color)), ctx);
            }
            ColorPickerOutput::Reset => {
                self.edit_tiles(&widget, &TileEdit::Color(tile.clone(), None), ctx);
                if let Some((_, editor)) = self.editor_for(&widget) {
                    let color = editor.effective_color(&tile, &ctx.palette());
                    if let Some(open) = self.color_picker.as_mut() {
                        open.picker = ColorPickerState::new(color);
                    }
                }
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::page(self, ctx)
    }

    /// The removal confirmation, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        Some(self.remove_dialog()?.over(
            modal::blank(),
            ctx.palette,
            ctx.window_size,
            Message::CancelRemove,
            Message::ConfirmRemove,
        ))
    }

    /// Whether a tile preview on the shown page moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        ctx.route == Route::Widgets
            && ctx.clock.any_active(
                self.previews
                    .values()
                    .flatten()
                    .flatten()
                    .map(|preview| preview as &dyn Animate),
            )
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        Subscription::batch([
            if ctx.route == Route::Widgets && ctx.main_visible {
                iced::time::every(POLL_INTERVAL).map(|_| Message::Poll)
            } else {
                Subscription::none()
            },
            if self.drag.is_some() {
                event::listen_with(drag_release)
            } else {
                Subscription::none()
            },
            if self.color_picker.is_some() && ctx.route == Route::Widgets {
                event::listen_with(escape_closes_picker)
            } else {
                Subscription::none()
            },
            if self.pending_remove.is_some() && ctx.route == Route::Widgets {
                event::listen_with(escape_cancels_remove)
            } else {
                Subscription::none()
            },
        ])
    }

    fn drain_feed(&mut self) {
        loop {
            match self.frames.try_recv() {
                Ok(frame) => self.feed.reduce(&FeedFrame::decode(frame)),
                Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
    }

    /// Records the outcome of a manager call and re-reads the overview.
    fn finish(&mut self, result: Result<(), String>, ctx: &mut AppCtx) {
        self.error = result.err();
        if let Some(error) = &self.error {
            ctx.toast_failure(
                "Widget change failed",
                &Failure::Rejected {
                    code: String::new(),
                    message: error.clone(),
                },
            );
        }
        self.refresh(ctx);
    }

    fn refresh(&mut self, ctx: &AppCtx) {
        self.revision = ctx.widgets.revision();
        self.overview = ctx.widgets.manager().overview();
        self.displays = ctx.widgets.desktop().displays();
        self.expanded
            .retain(|id| self.overview.widgets.iter().any(|w| &w.id == id));
        self.name_drafts
            .retain(|id, _| self.overview.widgets.iter().any(|w| &w.id == id));
        let picker_gone = self.color_picker.as_ref().is_some_and(|open| {
            !self
                .editor_for(&open.widget)
                .is_some_and(|(_, editor)| editor.selected.contains(&open.tile))
        });
        if picker_gone {
            self.color_picker = None;
        }
        self.rebuild_previews(ctx);
    }

    fn editor_for(&self, id: &str) -> Option<(WidgetKind, TileEditor)> {
        let widget = self.overview.widgets.iter().find(|w| w.id == id)?;
        let kind = WidgetKind::from_id(&widget.kind)?;
        let editor = TileEditor::new(kind, &widget.settings, self.feed.snapshot.as_deref())?;
        Some((kind, editor))
    }

    fn edit_tiles(&mut self, id: &str, edit: &TileEdit, ctx: &mut AppCtx) {
        let Some((_, mut editor)) = self.editor_for(id) else {
            return;
        };
        match edit {
            TileEdit::Toggle(tile) => editor.toggle(tile),
            TileEdit::MoveBy(tile, delta) => editor.move_by(tile, *delta),
            TileEdit::Scale(scale) => editor.set_chart_scale(*scale),
            TileEdit::TempBound(upper, delta) => editor.step_temp_bound(*upper, f64::from(*delta)),
            TileEdit::Color(tile, color) => editor.set_color(tile, *color),
            TileEdit::NetworkInterface(name) => editor.toggle_interface(name),
            TileEdit::NetworkAbsolute(absolute) => editor.set_network_absolute(*absolute),
        }
        self.save_tiles(id, &editor, ctx);
    }

    fn drop_tile(&mut self, drag: &Drag, ctx: &mut AppCtx) {
        let Some((_, mut editor)) = self.editor_for(&drag.widget) else {
            return;
        };
        let Some(target) = drag
            .over
            .as_ref()
            .and_then(|over| editor.selected.iter().position(|tile| tile == over))
        else {
            return;
        };
        editor.move_to(&drag.tile, target);
        self.save_tiles(&drag.widget, &editor, ctx);
    }

    fn save_tiles(&mut self, id: &str, editor: &TileEditor, ctx: &mut AppCtx) {
        let result = ctx
            .widgets
            .manager()
            .set_settings(id, editor.settings())
            .map(|_| ());
        self.finish(result, ctx);
    }

    /// One preview per selected tile, built from the fixed example snapshot so a preview never
    /// tracks live data.
    fn rebuild_previews(&mut self, ctx: &AppCtx) {
        let unit = ctx.ui.network_rate_unit;
        let mut previews = HashMap::new();
        for widget in &self.overview.widgets {
            let Some((kind, editor)) = self.editor_for(&widget.id) else {
                continue;
            };
            let built = editor
                .selected
                .iter()
                .map(|id| {
                    let snapshot = example_snapshot_for_tile(id);
                    let tile = build_tiles(Some(&snapshot), std::slice::from_ref(id), unit)
                        .into_iter()
                        .next()?;
                    TilePreview::new(kind, tile, editor.chart_config(), editor.color_for(id))
                })
                .collect();
            previews.insert(widget.id.clone(), built);
        }
        self.previews = previews;
    }
}

fn drag_release(
    event: Event,
    _status: event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Message::DragEnd),
        _ => None,
    }
}

/// Escape closes the picker even while its hex field has focus, which captures the key.
fn escape_cancels_remove(
    event: Event,
    status: event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    crate::kit::modal::escape_pressed(&event, status).then_some(Message::CancelRemove)
}

fn escape_closes_picker(
    event: Event,
    _status: event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Escape),
            ..
        }) => Some(Message::CloseColorPicker),
        _ => None,
    }
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self, ctx: &mut AppCtx) -> Message {
        if self.overview.widgets.is_empty() {
            let _ = self.update(Message::Add, ctx);
        }
        self.pending_remove = Some(self.overview.widgets[0].id.clone());
        Message::CancelRemove
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::kit::toast::ToastOptions;
    use crate::widgets::lib::tiles::TileSettings;
    use uplink_host::widgets::manager::WIDGET_NAME_MAX_CHARS;

    fn page(runtime: &tokio::runtime::Runtime, name: &str) -> (AppCtx, State) {
        let _guard = runtime.enter();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let dir =
            std::env::temp_dir().join(format!("uplink-widgets-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ctx.widgets = crate::widgets::WidgetsHandle::new(Some(dir), Arc::clone(&ctx.feed_hub));
        let state = State::new(&ctx);
        (ctx, state)
    }

    fn tiles_of(state: &State, index: usize) -> Vec<String> {
        TileSettings::parse(&state.overview.widgets[index].settings)
            .and_then(|s| s.tiles)
            .unwrap_or_default()
    }

    #[test]
    fn a_failed_widget_change_toasts_an_error() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "failure-toast");
        state.finish(Err("disk full".into()), &mut ctx);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].kind, ToastOptions::error("").kind);
        assert_eq!(toasts[0].message, "disk full");
    }
    #[test]
    fn only_the_memory_grid_has_legend_switches_and_each_saves_its_own_key() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "memory-switches");
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        for kind in WidgetKind::ALL {
            let _ = state.update(Message::PickKind(kind), &mut ctx);
            let _ = state.update(Message::Add, &mut ctx);
        }
        let p = ctx.palette();
        for widget in &state.overview.widgets {
            assert_eq!(
                view::memory_switches(widget, p).is_some(),
                widget.kind == "memory-grid",
                "{}",
                widget.kind
            );
        }

        let id = state
            .overview
            .widgets
            .iter()
            .find(|w| w.kind == "memory-grid")
            .unwrap()
            .id
            .clone();
        let stored = |ctx: &AppCtx| ctx.widgets.manager().view(&id).unwrap().settings;
        ctx.widgets
            .manager()
            .set_settings(
                &id,
                json!({ "showPercent": true, "showValue": true, "later": 1 }),
            )
            .unwrap();
        let _ = state.update(Message::Poll, &mut ctx);
        let _ = state.update(
            Message::MemorySwitch(id.clone(), "showPercent", false),
            &mut ctx,
        );
        assert_eq!(
            stored(&ctx),
            json!({ "showPercent": false, "showValue": true, "later": 1 })
        );
        let _ = state.update(
            Message::MemorySwitch(id.clone(), "showValue", false),
            &mut ctx,
        );
        assert_eq!(
            stored(&ctx),
            json!({ "showPercent": false, "showValue": false, "later": 1 })
        );
    }

    #[test]
    fn adding_a_widget_lists_it_with_the_chosen_kind_and_mode() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "add");
        let _ = state.update(Message::PickKind(WidgetKind::Gauges), &mut ctx);
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        assert_eq!(state.error, None);
        assert_eq!(state.overview.widgets.len(), 1);
        assert_eq!(state.overview.widgets[0].kind, "gauges");
        assert_eq!(state.overview.widgets[0].mode, WidgetMode::Window);
        let _ = state.update(
            Message::Remove(state.overview.widgets[0].id.clone()),
            &mut ctx,
        );
        let _ = state.update(Message::ConfirmRemove, &mut ctx);
        assert!(state.overview.widgets.is_empty());
    }

    #[test]
    fn removing_a_widget_with_items_needs_a_confirmation() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "remove-confirm");
        let _ = state.update(Message::PickKind(WidgetKind::Gauges), &mut ctx);
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();

        let _ = state.update(Message::Remove(id.clone()), &mut ctx);
        assert_eq!(state.overview.widgets.len(), 1);
        assert!(state.remove_dialog().is_some());
        let _ = state.update(Message::CancelRemove, &mut ctx);
        let _ = state.update(Message::ConfirmRemove, &mut ctx);
        assert_eq!(state.overview.widgets.len(), 1);

        let _ = state.update(Message::Remove(id), &mut ctx);
        let _ = state.update(Message::ConfirmRemove, &mut ctx);
        assert!(state.overview.widgets.is_empty());
    }

    #[test]
    fn rows_default_closed_and_removing_clears_the_open_state() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "rows");
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();
        let key = row_key(&id);
        assert!(!UiStateToggle::is_open(&ctx, &key, ROW_DEFAULT_OPEN));

        let open = UiStateToggle {
            key: key.clone(),
            open: true,
        };
        let _ = state.update(Message::Row(open), &mut ctx);
        assert!(UiStateToggle::is_open(&ctx, &key, ROW_DEFAULT_OPEN));

        let _ = state.update(Message::Remove(id), &mut ctx);
        let _ = state.update(Message::ConfirmRemove, &mut ctx);
        assert!(!ctx.ui.ui_state.contains_key(&key));
    }

    #[test]
    fn a_closed_row_still_builds_its_header_actions() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "row-view");
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let widget = &state.overview.widgets[0];
        assert!(!UiStateToggle::is_open(
            &ctx,
            &row_key(&widget.id),
            ROW_DEFAULT_OPEN
        ));
        let view_ctx = ViewCtx::new(&ctx);
        let _ = view::widget_item(&state, widget, 0, &view_ctx);
    }

    #[test]
    fn a_widget_label_is_its_name_or_the_numbered_default() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "label");
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let mut widget = state.overview.widgets[0].clone();
        let default = model::widget_label(&widget, 1);
        assert!(default.ends_with(" 2"));
        widget.name = Some("Rack".to_owned());
        assert_eq!(model::widget_label(&widget, 1), "Rack");
        assert_eq!(model::default_label(&widget, 1), default);
    }

    #[test]
    fn renaming_saves_the_draft_and_resetting_restores_the_default() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "rename");
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();

        let _ = state.update(Message::NameInput(id.clone(), "  Rack  ".into()), &mut ctx);
        assert_eq!(state.overview.widgets[0].name, None);
        let _ = state.update(Message::SaveName(id.clone()), &mut ctx);
        assert_eq!(state.overview.widgets[0].name.as_deref(), Some("Rack"));
        assert!(state.name_drafts.is_empty());

        let too_long = "x".repeat(WIDGET_NAME_MAX_CHARS + 1);
        let _ = state.update(Message::NameInput(id.clone(), too_long), &mut ctx);
        let _ = state.update(Message::SaveName(id.clone()), &mut ctx);
        assert_eq!(state.overview.widgets[0].name.as_deref(), Some("Rack"));
        assert!(view::name_error(&state.name_drafts[&id]).is_some());

        let _ = state.update(Message::ResetName(id), &mut ctx);
        assert_eq!(state.overview.widgets[0].name, None);
        assert!(state.name_drafts.is_empty());
    }

    #[test]
    fn a_remove_that_cannot_be_saved_keeps_the_widget_and_shows_the_error() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "remove-fails");
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();
        let dir = std::env::temp_dir().join(format!(
            "uplink-widgets-page-remove-fails-{}",
            std::process::id()
        ));
        std::fs::create_dir(dir.join("widgets.json.tmp")).unwrap();

        let _ = state.update(Message::Remove(id), &mut ctx);
        let _ = state.update(Message::ConfirmRemove, &mut ctx);
        assert_eq!(state.overview.widgets.len(), 1);
        assert!(state
            .error
            .as_deref()
            .is_some_and(|e| e.contains("could not save")));
    }

    #[test]
    fn tile_edits_persist_and_the_previews_follow() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "tiles");
        let _ = state.update(Message::PickKind(WidgetKind::CompactHorizontal), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();
        assert_eq!(state.previews[&id].len(), 4);

        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::MoveBy("memory".into(), -1)),
            &mut ctx,
        );
        assert_eq!(
            tiles_of(&state, 0),
            ["memory", "cpu-load", "gpu-load", "network-in"]
        );
        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::Toggle("cpu-temp".into())),
            &mut ctx,
        );
        assert_eq!(
            tiles_of(&state, 0).last().map(String::as_str),
            Some("cpu-temp")
        );
        assert_eq!(state.previews[&id].len(), 5);
        // GPU tiles preview with the example GPU.
        assert!(state.previews[&id][2].is_some());

        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::Scale(ChartScale::Dynamic)),
            &mut ctx,
        );
        assert_eq!(
            state.overview.widgets[0].settings["chartScale"],
            json!("dynamic")
        );
    }

    fn preview_color(state: &State, id: &str, index: usize, p: &crate::theme::Palette) -> Color {
        match &state.previews[id][index] {
            Some(TilePreview::Strip { tile, .. }) => tile.color(p),
            other => panic!("expected a strip preview, got {other:?}"),
        }
    }

    #[test]
    fn a_color_edit_persists_and_the_preview_follows() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "color-edit");
        let _ = state.update(Message::PickKind(WidgetKind::CompactHorizontal), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();
        let p = ctx.palette();
        let orange = Color::from_rgb8(255, 136, 0);
        assert_eq!(preview_color(&state, &id, 1, &p), p.accent2);

        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::Color("memory".into(), Some(orange))),
            &mut ctx,
        );
        assert_eq!(
            state.overview.widgets[0].settings["colors"],
            json!({ "memory": "#ff8800" })
        );
        assert_eq!(preview_color(&state, &id, 1, &p), orange);

        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::MoveBy("memory".into(), -1)),
            &mut ctx,
        );
        assert_eq!(preview_color(&state, &id, 0, &p), orange);
        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::Color("memory".into(), None)),
            &mut ctx,
        );
        assert_eq!(state.overview.widgets[0].settings.get("colors"), None);
        assert_eq!(preview_color(&state, &id, 0, &p), p.accent2);
    }

    #[test]
    fn the_color_picker_saves_settled_choices_and_previews_drags() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "color-picker");
        let _ = state.update(Message::PickKind(WidgetKind::CompactHorizontal), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();
        let p = ctx.palette();
        let open = |state: &mut State, ctx: &mut AppCtx| {
            let _ = state.update(
                Message::ToggleColorPicker(id.clone(), "cpu-load".into()),
                ctx,
            );
        };

        open(&mut state, &mut ctx);
        let picker = &state.color_picker.as_ref().unwrap().picker;
        assert_eq!(picker.hex(), crate::theme::color::to_hex(p.accent));

        let _ = state.update(
            Message::ColorPicker(ColorPickerEvent::Hex("#12345".into())),
            &mut ctx,
        );
        assert_eq!(state.overview.widgets[0].settings.get("colors"), None);
        let _ = state.update(
            Message::ColorPicker(ColorPickerEvent::Hex("123456".into())),
            &mut ctx,
        );
        assert_eq!(
            state.overview.widgets[0].settings["colors"],
            json!({ "cpu-load": "#123456" })
        );

        let _ = state.update(
            Message::ColorPicker(ColorPickerEvent::Channel(
                crate::theme::hsv::Channel::Value,
                1.0,
            )),
            &mut ctx,
        );
        let dragged = state.color_picker.as_ref().unwrap().picker.color();
        assert_eq!(preview_color(&state, &id, 0, &p), dragged);
        assert_eq!(
            state.overview.widgets[0].settings["colors"],
            json!({ "cpu-load": "#123456" })
        );
        let _ = state.update(Message::ColorPicker(ColorPickerEvent::Released), &mut ctx);
        assert_eq!(
            state.overview.widgets[0].settings["colors"]["cpu-load"],
            json!(crate::theme::color::to_hex(dragged))
        );

        let _ = state.update(Message::ColorPicker(ColorPickerEvent::Reset), &mut ctx);
        assert_eq!(state.overview.widgets[0].settings.get("colors"), None);
        assert_eq!(
            state.color_picker.as_ref().unwrap().picker.hex(),
            crate::theme::color::to_hex(p.accent)
        );

        let _ = state.update(Message::CloseColorPicker, &mut ctx);
        assert!(state.color_picker.is_none());
        open(&mut state, &mut ctx);
        open(&mut state, &mut ctx);
        assert!(state.color_picker.is_none());
        open(&mut state, &mut ctx);
        let _ = state.update(
            Message::Tiles(id.clone(), TileEdit::Toggle("cpu-load".into())),
            &mut ctx,
        );
        assert!(state.color_picker.is_none());
    }

    #[test]
    fn a_drag_drops_on_the_last_row_entered_and_a_miss_changes_nothing() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "drag");
        let _ = state.update(Message::PickKind(WidgetKind::CompactHorizontal), &mut ctx);
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();

        let _ = state.update(Message::DragStart(id.clone(), "cpu-load".into()), &mut ctx);
        let _ = state.update(Message::DragEnd, &mut ctx);
        assert_eq!(tiles_of(&state, 0).len(), 0);
        assert!(state.drag.is_none());

        let _ = state.update(Message::DragStart(id.clone(), "cpu-load".into()), &mut ctx);
        let _ = state.update(Message::DragOver(id.clone(), "network-in".into()), &mut ctx);
        let _ = state.update(Message::DragEnd, &mut ctx);
        assert_eq!(
            tiles_of(&state, 0),
            ["memory", "gpu-load", "network-in", "cpu-load"]
        );
    }

    #[test]
    fn an_unavailable_mode_cannot_be_picked() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "mode");
        let desktop = state
            .overview
            .modes
            .iter_mut()
            .find(|info| info.mode == WidgetMode::OnDesktop)
            .unwrap();
        desktop.available = false;
        let _ = state.update(Message::PickMode(WidgetMode::Window), &mut ctx);
        let _ = state.update(Message::PickMode(WidgetMode::OnDesktop), &mut ctx);
        assert_eq!(state.add_mode, WidgetMode::Window);
    }

    #[test]
    fn the_click_through_toggle_is_stored_by_the_manager() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "click-through");
        let _ = state.update(Message::Add, &mut ctx);
        let id = state.overview.widgets[0].id.clone();
        let _ = state.update(Message::SetClickThrough(id.clone(), true), &mut ctx);
        assert!(state.overview.widgets[0].click_through);
        assert!(ctx.widgets.manager().any_click_through());
        let _ = state.update(Message::SetClickThrough(id, false), &mut ctx);
        assert!(!state.overview.widgets[0].click_through);
        assert_eq!(state.error, None);
    }

    #[test]
    fn keep_open_is_stored_by_the_manager() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut ctx, mut state) = page(&runtime, "keep");
        let _ = state.update(Message::KeepOpen(false), &mut ctx);
        assert!(!state.overview.keep_open_when_main_closed);
        let _ = state.update(Message::KeepOpen(true), &mut ctx);
        assert!(state.overview.keep_open_when_main_closed);
    }
}
