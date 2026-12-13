//! The row every explorer table shows, and the cells shared by the views. Rows own their text,
//! so a frame only reads them and never walks the scan tree.

use std::cmp::Ordering;

use iced::widget::text::Wrapping;
use iced::widget::{button, container, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_osops::scan::{DirId, FileId, NodeRef};

use super::super::attribution::GroupKey;
use super::super::Message;
use super::Message as ExplorerMessage;
use crate::kit::badge::Tone;
use crate::kit::icon::Icon;
use crate::kit::table::TreeInfo;
use crate::theme::{ButtonKind, Palette};

/// What a row stands for; menus and actions are decided from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    Dir(DirId),
    File(FileId),
    /// A file type, by lowercase extension (empty: no extension).
    Ext(String),
    Group(GroupKey),
    /// A folder or file where a group's space starts.
    GroupNode(GroupKey, NodeRef),
    /// The pseudo-row for space the scan did not see.
    NotAccounted,
    /// "N more" under a group that lists only its largest places.
    More(GroupKey),
    /// Types beyond the listed ones.
    OtherTypes,
}

impl RowKey {
    /// The folder or file this row points at, when it points at one.
    pub fn node(&self) -> Option<NodeRef> {
        match self {
            Self::Dir(id) => Some(NodeRef::Dir(*id)),
            Self::File(id) => Some(NodeRef::File(*id)),
            Self::GroupNode(_, node) => Some(*node),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Marks {
    pub unreadable: bool,
    /// An ancestor of a search match, not a match itself.
    pub dimmed: bool,
    /// A fast-scan pseudo-folder or other row that is not a place on disk.
    pub pseudo: bool,
    pub measured: bool,
}

/// A short label with a tone; `muted` is for guesses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub text: String,
    pub tone: Tone,
    pub muted: bool,
}

impl Tag {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            muted: false,
        }
    }

    pub fn muted(mut self) -> Self {
        self.muted = true;
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: RowKey,
    pub name: String,
    /// The second text column: a folder, a type or a safety label.
    pub detail: String,
    /// Explains the row; shown as the name's hover text.
    pub note: Option<String>,
    pub size: u64,
    pub size_text: String,
    /// Share of the parent (or of the whole scan), 0 to 1.
    pub share: f32,
    pub items: String,
    /// The file type column of the file list.
    pub kind: String,
    pub attribution: Option<Tag>,
    /// Small text after the name ("unreadable", "link, not followed").
    pub suffix: Option<String>,
    pub marks: Marks,
    /// The row offers measuring with administrator rights.
    pub can_measure: bool,
    pub tree: TreeInfo,
}

impl Row {
    pub fn new(key: RowKey, name: impl Into<String>) -> Self {
        Self {
            key,
            name: name.into(),
            detail: String::new(),
            note: None,
            size: 0,
            size_text: String::new(),
            share: 0.0,
            items: String::new(),
            kind: String::new(),
            attribution: None,
            suffix: None,
            marks: Marks::default(),
            can_measure: false,
            tree: TreeInfo {
                depth: 0,
                has_children: false,
                expanded: false,
            },
        }
    }

    fn icon(&self) -> Option<Icon> {
        if self.marks.unreadable {
            Some(Icon::TriangleAlert)
        } else if self.marks.pseudo {
            Some(Icon::Info)
        } else {
            None
        }
    }
}

pub fn tree_info(row: &Row) -> TreeInfo {
    row.tree
}

fn line(content: impl Into<String>, color: iced::Color) -> Element<'static, Message> {
    text(content.into())
        .size(13)
        .color(color)
        .wrapping(Wrapping::None)
        .into()
}

pub fn name_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    let color = if row.marks.dimmed {
        p.text_muted
    } else {
        p.text
    };
    let mut cell = row![].spacing(6).align_y(Alignment::Center);
    if let Some(icon) = row.icon() {
        let tone = if row.marks.unreadable {
            p.warning
        } else {
            p.text_secondary
        };
        cell = cell.push(icon.view(13.0, tone));
    }
    cell = cell.push(
        text(row.name.as_str())
            .size(13)
            .color(color)
            .wrapping(Wrapping::None),
    );
    if let Some(suffix) = &row.suffix {
        cell = cell.push(
            text(suffix.as_str())
                .size(11)
                .color(p.text_muted)
                .wrapping(Wrapping::None),
        );
    }
    let cell: Element<'_, Message> = cell.into();
    match &row.note {
        Some(note) => crate::kit::tooltip::Tooltip::new(cell, note.clone()).view(p),
        None => cell,
    }
}

pub fn detail_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    text(row.detail.as_str())
        .size(13)
        .color(p.text_secondary)
        .wrapping(Wrapping::None)
        .into()
}

pub fn size_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    let color = if row.marks.dimmed {
        p.text_muted
    } else {
        p.text
    };
    line(row.size_text.clone(), color)
}

pub fn kind_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    line(row.kind.clone(), p.text_secondary)
}

pub fn items_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    line(row.items.clone(), p.text_secondary)
}

/// The share bar, with the Measure button in place of it on rows that offer measuring.
pub fn share_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    if row.can_measure {
        if let RowKey::Dir(id) = row.key {
            return button(text("Measure as administrator").size(11))
                .padding([2, 8])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::Explorer(ExplorerMessage::Measure(id)))
                .into();
        }
    }
    if row.marks.dimmed {
        return space().into();
    }
    share_bar(p, row.share)
}

pub fn attribution_cell(row: &Row, p: Palette) -> Element<'_, Message> {
    match &row.attribution {
        Some(tag) => {
            let color = if tag.muted {
                p.text_muted
            } else {
                tag.tone.color(&p)
            };
            line(tag.text.clone(), color)
        }
        None => space().into(),
    }
}

/// A flat bar `share` (0 to 1) full, drawn from two fixed-ratio containers so it costs no canvas.
pub fn share_bar<'a, M: 'a>(p: Palette, share: f32) -> Element<'a, M> {
    const SCALE: f32 = 1000.0;
    let filled = (share.clamp(0.0, 1.0) * SCALE).round() as u16;
    let track = container(space())
        .width(Length::Fill)
        .height(6)
        .style(p.fill(p.border, 3.0));
    let bar: Element<'a, M> = if filled == 0 {
        track.into()
    } else if filled >= SCALE as u16 {
        container(space())
            .width(Length::Fill)
            .height(6)
            .style(p.fill(p.accent, 3.0))
            .into()
    } else {
        iced::widget::stack![
            track,
            row![
                container(space())
                    .width(Length::FillPortion(filled))
                    .height(6)
                    .style(p.fill(p.accent, 3.0)),
                space().width(Length::FillPortion(SCALE as u16 - filled)),
            ]
        ]
        .into()
    };
    container(bar).width(Length::Fixed(90.0)).into()
}

pub fn by_size(a: &Row, b: &Row) -> Ordering {
    a.size.cmp(&b.size)
}

pub fn by_name(a: &Row, b: &Row) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}
