//! Appearance settings tab: theme gallery, custom theme editor, import and export, title bar
//! mode and renderer choice.

mod draft;
mod hsv;
mod roles;
mod store;
mod view;

use std::collections::HashMap;
use std::path::PathBuf;

use iced::{Element, Subscription, Task};
use serde_json::Value;

use self::draft::{with_custom, without_custom, ParentIndex, ThemeDraft};
use self::hsv::{Channel, Hsv};
use self::roles::Role;
use self::store::{to_pretty, ThemeStore};
use crate::config::{BackgroundSpeed, ControlFill, Renderer, TitleBar, TrayBadgeColours, UiConfig};
use crate::kit::modal;
use crate::kit::toast::{ToastKind, ToastOptions};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::color::{parse_hex, to_hex};
use crate::theme::{Palette, ThemeIssue, ThemeSpec, DEFAULT_THEME_ID};

/// One theme in the gallery.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub id: String,
    pub name: String,
    pub palette: Palette,
    pub custom: bool,
}

/// The theme being edited and the editor's transient input state.
#[derive(Debug)]
pub struct Editor {
    draft: ThemeDraft,
    /// What is on disk, for revert and the unsaved marker.
    saved: Value,
    /// The draft resolved against its parents; what the app currently previews.
    spec: ThemeSpec,
    selected: Option<Role>,
    /// Hex text mid-edit, kept until the text parses or the role is changed another way.
    hex: HashMap<Role, String>,
    /// Slider position for the selected role, so hue survives passing through grey.
    hsv: Option<(Role, Hsv)>,
}

impl Editor {
    fn dirty(&self) -> bool {
        self.draft.raw() != self.saved
    }

    fn hex_text(&self, role: Role) -> String {
        self.hex
            .get(&role)
            .cloned()
            .unwrap_or_else(|| to_hex(role.get(&self.spec.palette)))
    }

    fn hsv_for(&self, role: Role) -> Hsv {
        let color = role.get(&self.spec.palette);
        match self.hsv {
            Some((r, hsv)) if r == role && to_hex(hsv.to_color()) == to_hex(color) => hsv,
            _ => Hsv::from_color(color),
        }
    }
}

#[derive(Debug)]
pub struct State {
    store: Option<ThemeStore>,
    cards: Vec<Card>,
    issues: Vec<ThemeIssue>,
    editor: Option<Editor>,
    confirm_delete: Option<String>,
    /// Set while the dialog asks whether to drop unsaved edits.
    confirm_discard: bool,
    /// Import and export file dialogs that have not ended.
    file_dialogs: u32,
    /// The Graphics mode choice the running process started with; it only changes on restart.
    launch_renderer: Renderer,
}

#[derive(Debug, Clone)]
pub enum Message {
    Noop,
    Select(String),
    Duplicate(String),
    Edit(String),
    ExportResolved(String),
    ExportDraft,
    Exported(Result<Option<PathBuf>, String>),
    Import,
    ImportPicked(Option<PathBuf>),
    SetName(String),
    PickRole(Role),
    HexInput(Role, String),
    Hsv(Role, Channel, f32),
    Intensity(f32),
    TintAlpha(f32),
    Save,
    Revert,
    /// Close was asked for (header X, scrim or Escape); a dirty draft asks first.
    RequestCloseEditor,
    DiscardChanges,
    KeepEditing,
    /// Escape, resolved against whichever confirm or dialog is on top.
    Escape,
    AskDelete,
    CancelDelete,
    ConfirmDelete,
    TitleBar(TitleBar),
    /// In percent.
    InterfaceScale(u16),
    Renderer(Renderer),
    SmoothChartScroll(bool),
    RoundedCorners(bool),
    CornerRadius(u8),
    BackgroundSpeed(BackgroundSpeed),
    ControlFill(ControlFill),
    TrayBadgeColours(TrayBadgeColours),
    Motion(super::general::Message),
    /// Handled by the settings screen, which owns the shared hardware state.
    Hardware(super::hardware::Message),
}

const NO_THEME_FOLDER: &str = "Could not find a folder to store custom themes.";

fn notify(ctx: &mut AppCtx, kind: ToastKind, message: impl Into<String>) {
    ctx.toast(match kind {
        ToastKind::Info => ToastOptions::info(message),
        ToastKind::Success => ToastOptions::success(message),
        ToastKind::Warning => ToastOptions::warning(message),
        ToastKind::Error => ToastOptions::error(message),
    });
}

impl State {
    /// A file dialog, a confirmation or unsaved theme edits.
    pub fn blocks_restart(&self) -> bool {
        self.file_dialogs > 0
            || self.confirm_delete.is_some()
            || self.confirm_discard
            || self.editor.as_ref().is_some_and(Editor::dirty)
    }

    pub fn new(ctx: &AppCtx) -> Self {
        Self::with_store(ctx, ThemeStore::for_app())
    }

    fn with_store(ctx: &AppCtx, store: Option<ThemeStore>) -> Self {
        let mut state = Self {
            store,
            cards: Vec::new(),
            issues: Vec::new(),
            editor: None,
            confirm_delete: None,
            confirm_discard: false,
            file_dialogs: 0,
            launch_renderer: ctx.ui.renderer,
        };
        state.sync_lists(ctx);
        state
    }

    /// True when `configured` differs from the Graphics mode this process started with.
    fn renderer_restart_pending(&self, configured: Renderer) -> bool {
        configured != self.launch_renderer
    }

    fn sync_lists(&mut self, ctx: &AppCtx) {
        let registry = ctx.theme.registry();
        self.cards = registry
            .all()
            .map(|spec| Card {
                id: spec.id.clone(),
                name: spec.name.clone(),
                palette: spec.palette,
                custom: !registry.is_builtin(&spec.id),
            })
            .collect();
        self.issues = registry.errors().to_vec();
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Noop => {}
            Message::Select(id) => {
                if self.editor.as_ref().is_some_and(|e| e.draft.id() != id) {
                    self.close_editor(ctx);
                }
                ctx.update_config(|c| c.theme_id = id);
            }
            Message::Duplicate(id) => self.duplicate(&id, ctx),
            Message::Edit(id) => self.edit(&id, ctx),
            Message::ExportResolved(id) => {
                let spec = ctx.theme.registry().get(&id).clone();
                self.file_dialogs += 1;
                return export_task(ParentIndex::flatten(&spec), spec.id);
            }
            Message::ExportDraft => {
                if let Some(editor) = &self.editor {
                    self.file_dialogs += 1;
                    return export_task(editor.draft.raw(), editor.draft.id().to_owned());
                }
            }
            Message::Exported(result) => {
                self.file_dialogs = self.file_dialogs.saturating_sub(1);
                match result {
                    Ok(Some(path)) => notify(
                        ctx,
                        ToastKind::Success,
                        format!("Theme exported to {}", path.display()),
                    ),
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "theme export failed");
                        notify(
                            ctx,
                            ToastKind::Error,
                            "Could not export the theme. Check the destination and try again.",
                        );
                    }
                }
            }
            Message::Import => {
                self.file_dialogs += 1;
                return Task::perform(pick_theme_file(), Message::ImportPicked);
            }
            Message::ImportPicked(path) => {
                self.file_dialogs = self.file_dialogs.saturating_sub(1);
                if let Some(path) = path {
                    self.import(&path, ctx);
                }
            }
            Message::SetName(name) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.set_name(&name);
                    self.preview(ctx);
                }
            }
            Message::PickRole(role) => {
                if let Some(editor) = &mut self.editor {
                    editor.selected = (editor.selected != Some(role)).then_some(role);
                }
            }
            Message::HexInput(role, text) => {
                if let Some(editor) = &mut self.editor {
                    let parsed = parse_hex(text.trim());
                    editor.hex.insert(role, text);
                    if let Ok(color) = parsed {
                        editor.draft.set_color(role, color);
                        editor.hsv = None;
                        self.preview(ctx);
                    }
                }
            }
            Message::Hsv(role, channel, value) => {
                if let Some(editor) = &mut self.editor {
                    let hsv = editor.hsv_for(role).with(channel, value);
                    editor.hsv = Some((role, hsv));
                    editor.hex.remove(&role);
                    editor.draft.set_color(role, hsv.to_color());
                    self.preview(ctx);
                }
            }
            Message::Intensity(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.set_intensity(value);
                    self.preview(ctx);
                }
            }
            Message::TintAlpha(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.set_tint_alpha(value);
                    self.preview(ctx);
                }
            }
            Message::Save => self.save(ctx),
            Message::Revert => {
                if let Some(editor) = &mut self.editor {
                    if let Some(draft) = ThemeDraft::from_raw(editor.saved.clone()) {
                        editor.draft = draft;
                        editor.hex.clear();
                        editor.hsv = None;
                        self.preview(ctx);
                    }
                }
            }
            Message::RequestCloseEditor => self.request_close(ctx),
            Message::DiscardChanges => self.close_editor(ctx),
            Message::KeepEditing => self.confirm_discard = false,
            Message::Escape => {
                if self.confirm_delete.is_some() {
                    self.confirm_delete = None;
                } else if self.confirm_discard {
                    self.confirm_discard = false;
                } else {
                    self.request_close(ctx);
                }
            }
            Message::AskDelete => {
                self.confirm_delete = self.editor.as_ref().map(|e| e.draft.id().to_owned());
            }
            Message::CancelDelete => self.confirm_delete = None,
            Message::ConfirmDelete => self.delete(ctx),
            Message::TitleBar(mode) => ctx.update_config(|c| c.title_bar = mode),
            Message::InterfaceScale(percent) => ctx.update_config(|c| c.interface_scale = percent),
            Message::Renderer(renderer) => {
                ctx.update_config(|c| c.renderer = renderer);
                if self.renderer_restart_pending(renderer) {
                    ctx.chrome.request_restart(crate::copy::GRAPHICS_MODE);
                }
            }
            Message::SmoothChartScroll(on) => ctx.update_config(|c| c.smooth_chart_scroll = on),
            Message::RoundedCorners(on) => ctx.update_config(|c| c.rounded_corners = on),
            Message::CornerRadius(radius) => {
                ctx.update_config(|c| c.corner_radius = UiConfig::clamp_corner_radius(radius))
            }
            Message::BackgroundSpeed(level) => ctx.update_config(|c| c.background_speed = level),
            Message::ControlFill(level) => ctx.update_config(|c| c.control_fill = level),
            Message::TrayBadgeColours(colours) => {
                ctx.update_config(|c| c.tray_badge_colours = colours)
            }
            Message::Motion(m) => super::general::update(m, ctx),
            Message::Hardware(_) => {}
        }
        Task::none()
    }

    pub fn view<'a>(
        &'a self,
        ctx: &ViewCtx,
        hardware: &'a super::hardware::State,
    ) -> Element<'a, Message> {
        view::page(self, ctx, hardware)
    }

    /// The open dialogs, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        view::dialog(self, ctx)
    }

    pub fn subscription(&self, _ctx: &AppCtx) -> Subscription<Message> {
        let mut subscriptions = Vec::new();
        if self.editor.is_some() || self.confirm_delete.is_some() {
            subscriptions.push(iced::event::listen_with(|event, status, _| {
                modal::escape_pressed(&event, status).then_some(Message::Escape)
            }));
        }
        Subscription::batch(subscriptions)
    }

    /// Re-reads the theme list after the directory watch swapped the registry, and puts the
    /// draft back on screen if the reload replaced it with the file on disk.
    pub fn on_theme_reload(&mut self, ctx: &mut AppCtx) {
        self.sync_lists(ctx);
        let showing_draft = self.editor.as_ref().is_some_and(|e| {
            ctx.theme
                .registry()
                .custom()
                .iter()
                .find(|t| t.id == e.spec.id)
                == Some(&e.spec)
        });
        if self.editor.is_some() && !showing_draft {
            self.preview(ctx);
        }
    }

    /// Resolves the draft and swaps it into the live registry so every window follows.
    fn preview(&mut self, ctx: &mut AppCtx) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let parents = ParentIndex::from_registry(ctx.theme.registry());
        match editor.draft.resolve(&parents) {
            Ok(spec) => {
                editor.spec = spec.clone();
                let registry = with_custom(ctx.theme.registry(), spec);
                ctx.theme.replace_registry(registry, ctx.clock.now());
                self.sync_lists(ctx);
            }
            Err(err) => {
                tracing::warn!(error = %err, "theme is not valid");
                notify(
                    ctx,
                    ToastKind::Error,
                    "This theme is not valid. Check the theme file and try again.",
                );
            }
        }
    }

    fn open_editor(&mut self, draft: ThemeDraft, ctx: &mut AppCtx) {
        let parents = ParentIndex::from_registry(ctx.theme.registry());
        let spec = match draft.resolve(&parents) {
            Ok(spec) => spec,
            Err(err) => {
                tracing::warn!(error = %err, "theme cannot be edited");
                notify(
                    ctx,
                    ToastKind::Error,
                    "This theme cannot be edited. Check the theme file and try again.",
                );
                return;
            }
        };
        let id = draft.id().to_owned();
        self.editor = Some(Editor {
            saved: draft.raw(),
            draft,
            spec,
            selected: None,
            hex: HashMap::new(),
            hsv: None,
        });
        self.preview(ctx);
        ctx.update_config(|c| c.theme_id = id);
    }

    /// Closes a clean editor at once; a dirty one asks before the draft is dropped.
    fn request_close(&mut self, ctx: &mut AppCtx) {
        match &self.editor {
            Some(editor) if editor.dirty() => self.confirm_discard = true,
            Some(_) => self.close_editor(ctx),
            None => {}
        }
    }

    fn close_editor(&mut self, ctx: &mut AppCtx) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        self.confirm_delete = None;
        self.confirm_discard = false;
        let parents = ParentIndex::from_registry(ctx.theme.registry());
        let registry = match parents.resolve(&editor.saved) {
            Ok(saved) => with_custom(ctx.theme.registry(), saved.spec),
            Err(_) => without_custom(ctx.theme.registry(), editor.draft.id()),
        };
        ctx.theme.replace_registry(registry, ctx.clock.now());
        self.sync_lists(ctx);
    }

    fn duplicate(&mut self, source: &str, ctx: &mut AppCtx) {
        let Some(store) = self.store.clone() else {
            notify(ctx, ToastKind::Error, NO_THEME_FOLDER);
            return;
        };
        if self.editor.is_some() {
            self.close_editor(ctx);
        }
        let registry = ctx.theme.registry();
        let draft = ThemeDraft::duplicate(registry.get(source), &|id| {
            registry.contains(id) || store.read_raw(id).is_some()
        });
        if let Err(err) = store.save(&draft.raw()) {
            tracing::warn!(error = %err, "theme copy could not be stored");
            notify(
                ctx,
                ToastKind::Error,
                "Could not make a copy of the theme. Check the themes folder and try again.",
            );
            return;
        }
        self.open_editor(draft, ctx);
    }

    fn edit(&mut self, id: &str, ctx: &mut AppCtx) {
        if self.editor.as_ref().is_some_and(|e| e.draft.id() == id) {
            return;
        }
        if self.editor.is_some() {
            self.close_editor(ctx);
        }
        let draft = self
            .store
            .as_ref()
            .and_then(|s| s.read_raw(id))
            .and_then(ThemeDraft::from_raw);
        match draft {
            Some(draft) => self.open_editor(draft, ctx),
            None => notify(ctx, ToastKind::Error, "Could not read that theme file."),
        }
    }

    fn save(&mut self, ctx: &mut AppCtx) {
        let (Some(store), Some(editor)) = (&self.store, &mut self.editor) else {
            return;
        };
        let raw = editor.draft.raw();
        match store.save(&raw) {
            Ok(_) => {
                editor.saved = raw;
                let name = editor.draft.name().to_owned();
                notify(ctx, ToastKind::Success, format!("Saved {name}"));
            }
            Err(err) => {
                tracing::warn!(error = %err, "theme could not be saved");
                notify(
                    ctx,
                    ToastKind::Error,
                    "Could not save the theme. Check the themes folder and try again.",
                );
            }
        }
    }

    fn delete(&mut self, ctx: &mut AppCtx) {
        let Some(id) = self.confirm_delete.take() else {
            return;
        };
        if let Some(store) = &self.store {
            if let Err(err) = store.delete(&id) {
                tracing::warn!(error = %err, "theme could not be deleted");
                notify(
                    ctx,
                    ToastKind::Error,
                    "Could not delete the theme. Check the themes folder and try again.",
                );
                return;
            }
        }
        self.editor = None;
        self.confirm_discard = false;
        let registry = without_custom(ctx.theme.registry(), &id);
        ctx.theme.replace_registry(registry, ctx.clock.now());
        if ctx.ui.theme_id == id {
            ctx.update_config(|c| c.theme_id = DEFAULT_THEME_ID.to_owned());
        }
        self.sync_lists(ctx);
        notify(ctx, ToastKind::Info, "Theme deleted");
    }

    fn import(&mut self, path: &std::path::Path, ctx: &mut AppCtx) {
        let Some(store) = &self.store else {
            notify(ctx, ToastKind::Error, NO_THEME_FOLDER);
            return;
        };
        match store.import(path, ctx.theme.registry()) {
            Ok(imported) => {
                let parents = ParentIndex::from_registry(ctx.theme.registry());
                let resolved = store
                    .read_raw(&imported.id)
                    .and_then(|raw| parents.resolve(&raw).ok());
                if let Some(resolved) = resolved {
                    let registry = with_custom(ctx.theme.registry(), resolved.spec);
                    ctx.theme.replace_registry(registry, ctx.clock.now());
                    self.sync_lists(ctx);
                }
                let message = match imported.renamed_from {
                    Some(_) => format!(
                        "Imported as '{}' (a theme with that name already existed).",
                        imported.name
                    ),
                    None => format!("Imported '{}'.", imported.name),
                };
                notify(ctx, ToastKind::Success, message);
            }
            Err(message) => notify(ctx, ToastKind::Error, message),
        }
    }
}

fn export_task(value: Value, id: String) -> Task<Message> {
    Task::perform(save_theme_file(value, id), Message::Exported)
}

async fn pick_theme_file() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Import theme")
        .add_filter("Theme", &["json"])
        .pick_file()
        .await
        .map(|handle| handle.path().to_path_buf())
}

async fn save_theme_file(value: Value, id: String) -> Result<Option<PathBuf>, String> {
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title("Export theme")
        .set_file_name(format!("{id}.json"))
        .add_filter("Theme", &["json"])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    handle
        .write(to_pretty(&value).as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(handle.path().to_path_buf()))
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        self.confirm_delete = Some("glass".into());
        Message::CancelDelete
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::store::ThemeStore;
    use super::*;
    use crate::theme::ThemeRegistry;

    struct Fixture {
        _runtime: tokio::runtime::Runtime,
        dir: PathBuf,
        ctx: AppCtx,
        state: State,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let dir = std::env::temp_dir().join(format!(
                "uplink-appearance-state-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let ctx = AppCtx::detached(runtime.handle().clone());
            let state = State::with_store(&ctx, Some(ThemeStore::new(&dir)));
            Self {
                _runtime: runtime,
                dir,
                ctx,
                state,
            }
        }

        fn send(&mut self, message: Message) {
            let _ = self.state.update(message, &mut self.ctx);
            // The shell applies config changes after each update.
            if let Some(changed) = self.ctx.take_config_change() {
                self.ctx.theme.select(&changed.0.theme_id, Instant::now());
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn choosing_another_graphics_mode_requests_one_restart_and_the_running_mode_none() {
        let mut f = Fixture::new("renderer");
        let running = f.state.launch_renderer;
        let other = if running == Renderer::Software {
            Renderer::Gpu
        } else {
            Renderer::Software
        };
        let _ = f.state.update(Message::Renderer(running), &mut f.ctx);
        assert_eq!(f.ctx.chrome.take_restart_request(), None);
        let _ = f.state.update(Message::Renderer(other), &mut f.ctx);
        assert_eq!(
            f.ctx.chrome.take_restart_request().as_deref(),
            Some(crate::copy::GRAPHICS_MODE)
        );
        let _ = f.state.update(Message::Renderer(running), &mut f.ctx);
        assert_eq!(f.ctx.chrome.take_restart_request(), None);
    }

    #[test]
    fn smooth_chart_scroll_defaults_on_and_toggling_broadcasts_the_change() {
        let mut f = Fixture::new("smooth");
        assert!(f.ctx.ui.smooth_chart_scroll);
        let _ = f
            .state
            .update(Message::SmoothChartScroll(false), &mut f.ctx);
        let changed = f.ctx.take_config_change().expect("config change broadcast");
        assert!(!changed.0.smooth_chart_scroll);
        let _ = f.state.update(Message::SmoothChartScroll(true), &mut f.ctx);
        let changed = f.ctx.take_config_change().expect("config change broadcast");
        assert!(changed.0.smooth_chart_scroll);
    }

    #[test]
    fn motion_messages_write_the_motion_and_effects_fields() {
        use crate::config::{EffectsTier, ReducedMotion};
        use crate::features::settings::general;
        let mut f = Fixture::new("motion");
        let _ = f.state.update(
            Message::Motion(general::Message::ReducedMotion(ReducedMotion::Reduce)),
            &mut f.ctx,
        );
        assert_eq!(f.ctx.ui.reduced_motion, ReducedMotion::Reduce);
        let _ = f.state.update(
            Message::Motion(general::Message::EffectsTier(EffectsTier::High)),
            &mut f.ctx,
        );
        assert_eq!(f.ctx.ui.effects_tier, EffectsTier::High);
    }

    #[test]
    fn background_speed_writes_the_field_and_broadcasts_the_change() {
        let mut f = Fixture::new("bg-speed");
        assert_eq!(f.ctx.ui.background_speed, BackgroundSpeed::Normal);
        let _ = f
            .state
            .update(Message::BackgroundSpeed(BackgroundSpeed::None), &mut f.ctx);
        let changed = f.ctx.take_config_change().expect("config change broadcast");
        assert_eq!(changed.0.background_speed, BackgroundSpeed::None);
    }

    #[test]
    fn control_fill_writes_the_field_and_broadcasts_the_change() {
        let mut f = Fixture::new("control-fill");
        assert_eq!(f.ctx.ui.control_fill, ControlFill::Normal);
        let _ = f
            .state
            .update(Message::ControlFill(ControlFill::Solid), &mut f.ctx);
        let changed = f.ctx.take_config_change().expect("config change broadcast");
        assert_eq!(changed.0.control_fill, ControlFill::Solid);
    }

    #[test]
    fn tray_badge_colours_writes_the_field_and_broadcasts_the_change() {
        let mut f = Fixture::new("tray-badge");
        assert_eq!(f.ctx.ui.tray_badge_colours, TrayBadgeColours::Theme);
        let _ = f.state.update(
            Message::TrayBadgeColours(TrayBadgeColours::HighContrast),
            &mut f.ctx,
        );
        let changed = f.ctx.take_config_change().expect("config change broadcast");
        assert_eq!(changed.0.tray_badge_colours, TrayBadgeColours::HighContrast);
    }

    #[test]
    fn rounded_corners_writes_the_flag_and_broadcasts_the_change() {
        let mut f = Fixture::new("rounded");
        assert!(!f.ctx.ui.rounded_corners);
        let _ = f.state.update(Message::RoundedCorners(true), &mut f.ctx);
        let changed = f.ctx.take_config_change().expect("config change broadcast");
        assert!(changed.0.rounded_corners);
        assert!(f.ctx.ui.rounded_corners);
    }

    #[test]
    fn corner_radius_stores_the_clamped_value() {
        let mut f = Fixture::new("radius");
        let _ = f.state.update(Message::CornerRadius(99), &mut f.ctx);
        assert_eq!(f.ctx.ui.corner_radius, 24);
        let _ = f.state.update(Message::CornerRadius(1), &mut f.ctx);
        assert_eq!(f.ctx.ui.corner_radius, 4);
        let _ = f.state.update(Message::CornerRadius(17), &mut f.ctx);
        assert_eq!(f.ctx.ui.corner_radius, 17);
    }

    #[test]
    fn duplicate_opens_the_editor_on_an_applied_extends_theme() {
        let mut f = Fixture::new("dup");
        f.send(Message::Duplicate("glass".into()));
        let editor = f.state.editor.as_ref().unwrap();
        assert_eq!(editor.draft.id(), "glass-custom");
        assert_eq!(f.ctx.ui.theme_id, "glass-custom");
        assert_eq!(f.ctx.theme.id(), "glass-custom");
        assert!(!editor.dirty());
        assert!(f
            .state
            .cards
            .iter()
            .any(|c| c.id == "glass-custom" && c.custom));
    }

    #[test]
    fn edits_apply_live_and_revert_restores_the_saved_theme() {
        let mut f = Fixture::new("live");
        f.send(Message::Duplicate("glass".into()));
        f.send(Message::HexInput(Role::Accent, "#ff00aa".into()));
        assert_eq!(to_hex(f.ctx.theme.spec().palette.accent), "#ff00aa");
        assert!(f.state.editor.as_ref().unwrap().dirty());
        f.send(Message::Revert);
        let glass = ThemeRegistry::builtin().get("glass").palette.accent;
        assert_eq!(f.ctx.theme.spec().palette.accent, glass);
    }

    #[test]
    fn save_writes_the_edit_to_disk() {
        let mut f = Fixture::new("save");
        f.send(Message::Duplicate("glass".into()));
        f.send(Message::Hsv(Role::Accent, Channel::Alpha, 0.5));
        f.send(Message::Save);
        let raw = ThemeStore::new(&f.dir).read_raw("glass-custom").unwrap();
        assert_eq!(
            raw["palette"]["accent"],
            to_hex(f.state.editor.as_ref().unwrap().spec.palette.accent)
        );
        assert!(!f.state.editor.as_ref().unwrap().dirty());
    }

    #[test]
    fn closing_a_clean_editor_closes_it_and_keeps_the_saved_theme() {
        let mut f = Fixture::new("close-clean");
        f.send(Message::Duplicate("glass".into()));
        f.send(Message::RequestCloseEditor);
        assert!(f.state.editor.is_none());
        assert!(!f.state.confirm_discard);
        assert_eq!(f.ctx.theme.id(), "glass-custom");
    }

    #[test]
    fn closing_a_dirty_editor_asks_first_and_keeps_the_draft() {
        let mut f = Fixture::new("close-dirty");
        f.send(Message::Duplicate("glass".into()));
        f.send(Message::HexInput(Role::Accent, "#ff00aa".into()));
        f.send(Message::RequestCloseEditor);
        assert!(f.state.confirm_discard);
        assert!(f.state.editor.as_ref().unwrap().dirty());
        assert_eq!(to_hex(f.ctx.theme.spec().palette.accent), "#ff00aa");
        f.send(Message::KeepEditing);
        assert!(!f.state.confirm_discard);
        assert!(f.state.editor.is_some());
    }

    #[test]
    fn discarding_reverts_the_live_preview() {
        let mut f = Fixture::new("discard");
        f.send(Message::Duplicate("glass".into()));
        let before = f.ctx.theme.spec().palette.accent;
        f.send(Message::HexInput(Role::Accent, "#ff00aa".into()));
        f.send(Message::RequestCloseEditor);
        f.send(Message::DiscardChanges);
        assert!(f.state.editor.is_none());
        assert!(!f.state.confirm_discard);
        assert_eq!(f.ctx.theme.spec().palette.accent, before);
    }

    #[test]
    fn escape_closes_the_topmost_layer_first() {
        let mut f = Fixture::new("escape");
        f.send(Message::Duplicate("glass".into()));
        f.send(Message::HexInput(Role::Accent, "#ff00aa".into()));
        f.send(Message::AskDelete);
        f.send(Message::Escape);
        assert!(f.state.confirm_delete.is_none());
        assert!(f.state.editor.is_some() && !f.state.confirm_discard);
        f.send(Message::Escape);
        assert!(f.state.confirm_discard);
        f.send(Message::Escape);
        assert!(!f.state.confirm_discard);
        assert!(f.state.editor.is_some());
    }

    #[test]
    fn deleting_the_active_theme_switches_to_glass() {
        let mut f = Fixture::new("delete");
        f.send(Message::Duplicate("tron".into()));
        assert_eq!(f.ctx.ui.theme_id, "tron-custom");
        f.send(Message::AskDelete);
        f.send(Message::ConfirmDelete);
        assert_eq!(f.ctx.ui.theme_id, DEFAULT_THEME_ID);
        assert_eq!(f.ctx.theme.id(), DEFAULT_THEME_ID);
        assert!(f.state.editor.is_none());
        assert!(f.state.cards.iter().all(|c| c.id != "tron-custom"));
        assert!(ThemeStore::new(&f.dir).read_raw("tron-custom").is_none());
    }
}
