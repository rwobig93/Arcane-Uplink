//! Themed context menu: items, separators and multi-line headers in a fixed-width column.
//!
//! The menu is a model plus a view. Its height follows from the entries alone ([`ContextMenu::size`])
//! so a popup window can be created at the exact size before anything is laid out. Rows report
//! hover and selection by entry index ([`MenuMessage`]); the owner keeps the highlighted index and
//! resolves a selection through [`ContextMenu::action`]. iced 0.14 buttons are not focusable, so
//! keyboard handling is the owner's job through the pure [`MenuNav`] helper.

use iced::alignment::Vertical;
use iced::keyboard::key::Named;
use iced::keyboard::Key;
use iced::widget::{button, column, container, mouse_area, row, scrollable, space, text, Column};
use iced::{Background, Border, Color, Element, Length, Shadow, Size, Theme};

use super::icon::Icon;
use crate::theme::color::with_alpha;
use crate::theme::style::glow_shadow;
use crate::theme::Palette;

/// Default menu width in logical pixels.
pub const DEFAULT_WIDTH: f32 = 240.0;
/// Inner padding of the menu frame; the 1 px border sits inside it.
const PADDING: f32 = 5.0;
const ITEM_HEIGHT: f32 = 28.0;
/// Extra height of an item that shows a hint line under its label.
const HINT_HEIGHT: f32 = 14.0;
const SEPARATOR_HEIGHT: f32 = 9.0;
const HEADER_LINE_HEIGHT: f32 = 17.0;
const HEADER_PADDING_Y: f32 = 6.0;
const CHECK_COLUMN: f32 = 14.0;
const ICON_COLUMN: f32 = 16.0;
const LABEL_SIZE: f32 = 13.0;
const SMALL_SIZE: f32 = 11.0;
const RADIUS: f32 = 8.0;
/// Widest a menu grows to fit its labels.
pub const MAX_FIT_WIDTH: f32 = 420.0;
/// Conservative per-character widths used to size a menu without measuring text.
const LABEL_GLYPH: f32 = 7.2;
const SMALL_GLYPH: f32 = 6.2;
const HEADER_GLYPH: f32 = 6.8;

/// One selectable row.
#[derive(Debug, Clone)]
pub struct MenuItem<A> {
    pub label: String,
    pub icon: Option<Icon>,
    /// Right-aligned hint such as a key name; display only.
    pub shortcut_hint: Option<String>,
    /// Muted second line under the label, e.g. why the item is disabled.
    pub hint: Option<String>,
    pub enabled: bool,
    /// `Some` reserves a check column; `Some(true)` draws the mark.
    pub checked: Option<bool>,
    pub danger: bool,
    pub action: A,
}

impl<A> MenuItem<A> {
    pub fn new(label: impl Into<String>, action: A) -> Self {
        Self {
            label: label.into(),
            icon: None,
            shortcut_hint: None,
            hint: None,
            enabled: true,
            checked: None,
            danger: false,
            action,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn shortcut_hint(mut self, hint: impl Into<String>) -> Self {
        self.shortcut_hint = Some(hint.into());
        self
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    fn height(&self) -> f32 {
        ITEM_HEIGHT
            + if self.hint.is_some() {
                HINT_HEIGHT
            } else {
                0.0
            }
    }

    fn map<B>(self, f: &impl Fn(A) -> B) -> MenuItem<B> {
        MenuItem {
            label: self.label,
            icon: self.icon,
            shortcut_hint: self.shortcut_hint,
            hint: self.hint,
            enabled: self.enabled,
            checked: self.checked,
            danger: self.danger,
            action: f(self.action),
        }
    }
}

#[derive(Debug, Clone)]
pub enum MenuEntry<A> {
    Item(MenuItem<A>),
    Separator,
    /// Non-interactive text; each `\n` starts a new line. Lines never wrap.
    Header(String),
}

impl<A> MenuEntry<A> {
    fn height(&self) -> f32 {
        match self {
            MenuEntry::Item(item) => item.height(),
            MenuEntry::Separator => SEPARATOR_HEIGHT,
            MenuEntry::Header(header) => header_height(header),
        }
    }

    fn selectable(&self) -> bool {
        matches!(self, MenuEntry::Item(item) if item.enabled)
    }
}

fn header_height(header: &str) -> f32 {
    header.lines().count().max(1) as f32 * HEADER_LINE_HEIGHT + 2.0 * HEADER_PADDING_Y
}

/// What a menu row reports, by entry index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuMessage {
    Hover(usize),
    Select(usize),
}

/// How the menu frame is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuFrame {
    /// Rounded with a glow, drawn over other content.
    Inline,
    /// Square and shadowless, filling a popup window whose corners and shadow the OS draws.
    Window,
}

#[derive(Debug, Clone)]
pub struct ContextMenu<A> {
    entries: Vec<MenuEntry<A>>,
    width: f32,
    max_height: Option<f32>,
}

impl<A> Default for ContextMenu<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> ContextMenu<A> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            width: DEFAULT_WIDTH,
            max_height: None,
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Caps the height; a taller menu scrolls inside the frame.
    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = Some(max_height.max(ITEM_HEIGHT + 2.0 * PADDING));
        self
    }

    /// Widens the menu to hold its longest label or header line, between the default width and
    /// [`MAX_FIT_WIDTH`]. Text is not measured: a per-character estimate errs on the wide side.
    pub fn fit_width(mut self) -> Self {
        self.width = self.wanted_width().clamp(DEFAULT_WIDTH, MAX_FIT_WIDTH);
        self
    }

    fn wanted_width(&self) -> f32 {
        let columns = self.columns();
        let lead = (if columns.check {
            CHECK_COLUMN + 8.0
        } else {
            0.0
        }) + (if columns.icon { ICON_COLUMN + 8.0 } else { 0.0 });
        let chars = |text: &str| text.chars().count() as f32;
        self.entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(item) => {
                    let label = chars(&item.label) * LABEL_GLYPH;
                    let hint = item.hint.as_deref().map_or(0.0, |h| chars(h) * SMALL_GLYPH);
                    let shortcut = item
                        .shortcut_hint
                        .as_deref()
                        .map_or(0.0, |s| chars(s) * SMALL_GLYPH + 8.0);
                    lead + label.max(hint) + shortcut + 16.0 + 2.0 * PADDING
                }
                MenuEntry::Header(header) => {
                    header.lines().map(chars).fold(0.0, f32::max) * HEADER_GLYPH
                        + 20.0
                        + 2.0 * PADDING
                }
                MenuEntry::Separator => 0.0,
            })
            .fold(0.0, f32::max)
    }

    pub fn item(mut self, item: MenuItem<A>) -> Self {
        self.entries.push(MenuEntry::Item(item));
        self
    }

    pub fn separator(mut self) -> Self {
        self.entries.push(MenuEntry::Separator);
        self
    }

    pub fn header(mut self, header: impl Into<String>) -> Self {
        self.entries.push(MenuEntry::Header(header.into()));
        self
    }

    pub fn push(&mut self, entry: MenuEntry<A>) {
        self.entries.push(entry);
    }

    pub fn entries(&self) -> &[MenuEntry<A>] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Logical size of the rendered menu: the fixed width and the summed entry heights.
    pub fn size(&self) -> Size {
        let height = self.content_height() + 2.0 * PADDING;
        Size::new(
            self.width,
            self.max_height.map_or(height, |max| height.min(max)),
        )
    }

    fn content_height(&self) -> f32 {
        self.entries.iter().map(MenuEntry::height).sum()
    }

    /// The action of entry `index` when it is an enabled item.
    pub fn action(&self, index: usize) -> Option<&A> {
        match self.entries.get(index)? {
            MenuEntry::Item(item) if item.enabled => Some(&item.action),
            _ => None,
        }
    }

    pub fn nav(&self) -> MenuNav {
        MenuNav::new(self.entries.iter().map(MenuEntry::selectable).collect())
    }

    pub fn map<B>(self, f: impl Fn(A) -> B) -> ContextMenu<B> {
        ContextMenu {
            entries: self
                .entries
                .into_iter()
                .map(|entry| match entry {
                    MenuEntry::Item(item) => MenuEntry::Item(item.map(&f)),
                    MenuEntry::Separator => MenuEntry::Separator,
                    MenuEntry::Header(header) => MenuEntry::Header(header),
                })
                .collect(),
            width: self.width,
            max_height: self.max_height,
        }
    }

    fn columns(&self) -> Columns {
        Columns {
            check: self
                .entries
                .iter()
                .any(|e| matches!(e, MenuEntry::Item(i) if i.checked.is_some())),
            icon: self
                .entries
                .iter()
                .any(|e| matches!(e, MenuEntry::Item(i) if i.icon.is_some())),
        }
    }

    /// Inline menu, highlighting `hovered`.
    pub fn view(&self, p: Palette, hovered: Option<usize>) -> Element<'_, MenuMessage> {
        self.view_framed(p, hovered, MenuFrame::Inline)
    }

    pub fn view_framed(
        &self,
        p: Palette,
        hovered: Option<usize>,
        frame: MenuFrame,
    ) -> Element<'_, MenuMessage> {
        let columns = self.columns();
        let rows = self
            .entries
            .iter()
            .enumerate()
            .fold(Column::new(), |rows, (index, entry)| {
                rows.push(match entry {
                    MenuEntry::Item(item) => {
                        item_view(item, index, hovered == Some(index), columns, p)
                    }
                    MenuEntry::Separator => separator_view(p),
                    MenuEntry::Header(header) => header_view(header, p),
                })
            });
        let size = self.size();
        let scrolls = self
            .max_height
            .is_some_and(|max| self.content_height() + 2.0 * PADDING > max);
        let body: Element<'_, MenuMessage> = if scrolls {
            scrollable(rows)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            rows.into()
        };
        let (radius, shadow) = match frame {
            MenuFrame::Inline => (RADIUS, glow_shadow(p.glow, 0.25, 18.0)),
            MenuFrame::Window => (0.0, Shadow::default()),
        };
        let card = p.card();
        container(body)
            .padding(PADDING)
            .width(Length::Fixed(size.width))
            .height(Length::Fixed(size.height))
            .style(move |theme: &Theme| {
                let base = card(theme);
                container::Style {
                    border: Border {
                        color: p.border_strong,
                        radius: radius.into(),
                        ..base.border
                    },
                    shadow,
                    ..base
                }
            })
            .into()
    }
}

/// Leading columns reserved across every item so labels line up.
#[derive(Debug, Clone, Copy)]
struct Columns {
    check: bool,
    icon: bool,
}

fn item_view<A>(
    item: &MenuItem<A>,
    index: usize,
    hovered: bool,
    columns: Columns,
    p: Palette,
) -> Element<'_, MenuMessage> {
    let fg = if !item.enabled {
        p.text_muted
    } else if item.danger {
        p.danger
    } else {
        p.text
    };
    let tint = if item.danger { p.danger } else { p.accent };
    let background = if hovered && item.enabled {
        with_alpha(tint, 0.16)
    } else {
        Color::TRANSPARENT
    };

    let mut content = row![].spacing(8).align_y(Vertical::Center);
    if columns.check {
        let mark = if item.checked == Some(true) {
            "\u{2713}"
        } else {
            ""
        };
        let color = if item.enabled { p.accent } else { p.text_muted };
        content = content.push(
            container(text(mark).size(LABEL_SIZE).color(color)).width(Length::Fixed(CHECK_COLUMN)),
        );
    }
    if columns.icon {
        let glyph: Element<'_, MenuMessage> = match item.icon {
            Some(icon) => icon.view(14.0, fg).into(),
            None => space().into(),
        };
        content = content.push(container(glyph).width(Length::Fixed(ICON_COLUMN)));
    }
    let mut label = column![text(item.label.as_str())
        .size(LABEL_SIZE)
        .color(fg)
        .wrapping(text::Wrapping::None)];
    if let Some(hint) = &item.hint {
        label = label.push(
            text(hint.as_str())
                .size(SMALL_SIZE)
                .color(p.text_muted)
                .wrapping(text::Wrapping::None),
        );
    }
    content = content.push(container(label).width(Length::Fill).clip(true));
    if let Some(shortcut) = &item.shortcut_hint {
        content = content.push(
            text(shortcut.as_str())
                .size(SMALL_SIZE)
                .color(p.text_muted)
                .wrapping(text::Wrapping::None),
        );
    }

    let mut row_button = button(
        container(content)
            .padding([0, 8])
            .height(Length::Fill)
            .align_y(Vertical::Center),
    )
    .padding(0)
    .width(Length::Fill)
    .height(Length::Fixed(item.height()))
    .style(move |_: &Theme, _| button::Style {
        background: Some(Background::Color(background)),
        text_color: fg,
        border: Border {
            radius: 5.0.into(),
            ..Border::default()
        },
        ..button::Style::default()
    });
    if item.enabled {
        row_button = row_button.on_press(MenuMessage::Select(index));
    }
    mouse_area(row_button)
        .on_enter(MenuMessage::Hover(index))
        .into()
}

fn separator_view<'a>(p: Palette) -> Element<'a, MenuMessage> {
    container(
        container(space())
            .width(Length::Fill)
            .height(Length::Fixed(1.0))
            .style(move |_: &Theme| container::Style {
                background: Some(Background::Color(p.border)),
                ..container::Style::default()
            }),
    )
    .padding([4, 6])
    .height(Length::Fixed(SEPARATOR_HEIGHT))
    .into()
}

fn header_view(header: &str, p: Palette) -> Element<'_, MenuMessage> {
    let lines = header
        .lines()
        .enumerate()
        .fold(Column::new(), |lines, (index, line)| {
            let color = if index == 0 { p.text } else { p.text_secondary };
            lines.push(
                container(
                    text(line)
                        .size(12)
                        .color(color)
                        .wrapping(text::Wrapping::None),
                )
                .height(Length::Fixed(HEADER_LINE_HEIGHT))
                .align_y(Vertical::Center),
            )
        });
    container(lines)
        .padding([HEADER_PADDING_Y, 10.0])
        .width(Length::Fill)
        .height(Length::Fixed(header_height(header)))
        .clip(true)
        .into()
}

/// What a key press means for a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    /// Highlight this entry.
    Move(usize),
    /// Run the highlighted entry.
    Activate(usize),
    Dismiss,
    Ignored,
}

/// Keyboard navigation over the selectable entries of a menu (enabled items only). Moves wrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuNav {
    selectable: Vec<bool>,
}

impl MenuNav {
    pub fn new(selectable: Vec<bool>) -> Self {
        Self { selectable }
    }

    pub fn first(&self) -> Option<usize> {
        self.selectable.iter().position(|s| *s)
    }

    pub fn last(&self) -> Option<usize> {
        self.selectable.iter().rposition(|s| *s)
    }

    /// The next selectable entry after `current`, wrapping; the first one when nothing is
    /// highlighted.
    pub fn next(&self, current: Option<usize>) -> Option<usize> {
        let Some(current) = current else {
            return self.first();
        };
        let len = self.selectable.len();
        (1..=len)
            .map(|step| (current + step) % len)
            .find(|&index| self.selectable[index])
    }

    /// The previous selectable entry before `current`, wrapping; the last one when nothing is
    /// highlighted.
    pub fn previous(&self, current: Option<usize>) -> Option<usize> {
        let Some(current) = current else {
            return self.last();
        };
        let len = self.selectable.len();
        (1..=len)
            .map(|step| (current + len * 2 - step) % len)
            .find(|&index| self.selectable[index])
    }

    pub fn is_selectable(&self, index: usize) -> bool {
        self.selectable.get(index).copied().unwrap_or(false)
    }

    pub fn on_key(&self, current: Option<usize>, key: &Key) -> MenuKey {
        let moved = |index: Option<usize>| index.map_or(MenuKey::Ignored, MenuKey::Move);
        match key {
            Key::Named(Named::ArrowDown) => moved(self.next(current)),
            Key::Named(Named::ArrowUp) => moved(self.previous(current)),
            Key::Named(Named::Home) | Key::Named(Named::PageUp) => moved(self.first()),
            Key::Named(Named::End) | Key::Named(Named::PageDown) => moved(self.last()),
            Key::Named(Named::Enter | Named::Space) => match current {
                Some(index) if self.is_selectable(index) => MenuKey::Activate(index),
                _ => MenuKey::Ignored,
            },
            Key::Named(Named::Escape) => MenuKey::Dismiss,
            _ => MenuKey::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_width_grows_for_long_labels_and_stays_in_range() {
        let short = ContextMenu::new()
            .item(MenuItem::new("Show", "x"))
            .fit_width();
        assert_eq!(short.size().width, DEFAULT_WIDTH);
        let long = ContextMenu::new()
            .item(MenuItem::new(
                "Look up 203.0.113.7 on the web in a long tail",
                "x",
            ))
            .fit_width();
        assert!(long.size().width > DEFAULT_WIDTH);
        let huge = ContextMenu::new()
            .item(MenuItem::new("x".repeat(500), "x"))
            .fit_width();
        assert_eq!(huge.size().width, MAX_FIT_WIDTH);
    }

    #[test]
    fn max_height_caps_the_size() {
        let menu = sample();
        let full = menu.size().height;
        assert_eq!(menu.clone().max_height(full + 100.0).size().height, full);
        assert_eq!(menu.max_height(100.0).size().height, 100.0);
    }

    fn sample() -> ContextMenu<&'static str> {
        ContextMenu::new()
            .header("CPU 12%\nMemory 41%")
            .item(MenuItem::new("Show", "show"))
            .item(MenuItem::new("Disabled", "disabled").enabled(false))
            .separator()
            .item(MenuItem::new("Refresh", "refresh").hint("Reads the agent now"))
            .item(MenuItem::new("Quit", "quit").danger(true))
    }

    fn named(key: Named) -> Key {
        Key::Named(key)
    }

    #[test]
    fn size_is_the_fixed_width_and_the_summed_entry_heights() {
        let size = sample().size();
        assert_eq!(size.width, DEFAULT_WIDTH);
        let header = 2.0 * HEADER_LINE_HEIGHT + 2.0 * HEADER_PADDING_Y;
        let items = 3.0 * ITEM_HEIGHT + (ITEM_HEIGHT + HINT_HEIGHT);
        assert_eq!(
            size.height,
            header + items + SEPARATOR_HEIGHT + 2.0 * PADDING
        );
        assert_eq!(ContextMenu::<()>::new().width(300.0).size().width, 300.0);
    }

    #[test]
    fn an_empty_header_still_takes_one_line() {
        let menu = ContextMenu::<()>::new().header("");
        assert_eq!(
            menu.size().height,
            HEADER_LINE_HEIGHT + 2.0 * HEADER_PADDING_Y + 2.0 * PADDING
        );
    }

    #[test]
    fn only_enabled_items_have_an_action() {
        let menu = sample();
        assert_eq!(menu.action(0), None, "header");
        assert_eq!(menu.action(1), Some(&"show"));
        assert_eq!(menu.action(2), None, "disabled");
        assert_eq!(menu.action(3), None, "separator");
        assert_eq!(menu.action(5), Some(&"quit"));
        assert_eq!(menu.action(99), None);
    }

    #[test]
    fn map_keeps_the_entries_and_converts_actions() {
        let menu = sample().map(str::len);
        assert_eq!(menu.entries().len(), 6);
        assert_eq!(menu.action(4), Some(&"refresh".len()));
        assert_eq!(menu.size(), sample().size());
    }

    #[test]
    fn arrows_skip_headers_separators_and_disabled_items_and_wrap() {
        let nav = sample().nav();
        let down = named(Named::ArrowDown);
        let up = named(Named::ArrowUp);
        assert_eq!(nav.on_key(None, &down), MenuKey::Move(1));
        assert_eq!(nav.on_key(Some(1), &down), MenuKey::Move(4));
        assert_eq!(nav.on_key(Some(4), &down), MenuKey::Move(5));
        assert_eq!(nav.on_key(Some(5), &down), MenuKey::Move(1));
        assert_eq!(nav.on_key(None, &up), MenuKey::Move(5));
        assert_eq!(nav.on_key(Some(1), &up), MenuKey::Move(5));
        assert_eq!(nav.on_key(Some(4), &up), MenuKey::Move(1));
    }

    #[test]
    fn moving_from_a_hovered_disabled_item_finds_its_neighbours() {
        let nav = sample().nav();
        assert_eq!(nav.next(Some(2)), Some(4));
        assert_eq!(nav.previous(Some(2)), Some(1));
    }

    #[test]
    fn home_and_end_jump_to_the_first_and_last_selectable_items() {
        let nav = sample().nav();
        assert_eq!(nav.on_key(Some(4), &named(Named::Home)), MenuKey::Move(1));
        assert_eq!(nav.on_key(Some(1), &named(Named::End)), MenuKey::Move(5));
    }

    #[test]
    fn enter_activates_only_a_selectable_highlight() {
        let nav = sample().nav();
        let enter = named(Named::Enter);
        assert_eq!(nav.on_key(Some(4), &enter), MenuKey::Activate(4));
        assert_eq!(
            nav.on_key(Some(4), &named(Named::Space)),
            MenuKey::Activate(4)
        );
        assert_eq!(nav.on_key(Some(2), &enter), MenuKey::Ignored);
        assert_eq!(nav.on_key(None, &enter), MenuKey::Ignored);
    }

    #[test]
    fn escape_dismisses_and_other_keys_are_ignored() {
        let nav = sample().nav();
        assert_eq!(nav.on_key(Some(1), &named(Named::Escape)), MenuKey::Dismiss);
        assert_eq!(
            nav.on_key(Some(1), &Key::Character("a".into())),
            MenuKey::Ignored
        );
    }

    #[test]
    fn a_menu_without_selectable_items_never_moves() {
        let nav = ContextMenu::<()>::new()
            .header("Nothing here")
            .separator()
            .item(MenuItem::new("Off", ()).enabled(false))
            .nav();
        assert_eq!(nav.on_key(None, &named(Named::ArrowDown)), MenuKey::Ignored);
        assert_eq!(
            nav.on_key(Some(2), &named(Named::ArrowUp)),
            MenuKey::Ignored
        );
        assert_eq!(nav.first(), None);
        let empty = ContextMenu::<()>::new().nav();
        assert_eq!(empty.next(None), None);
    }
}
