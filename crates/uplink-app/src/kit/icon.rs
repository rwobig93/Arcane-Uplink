//! Kit component: glyphs from the bundled Lucide icon font.

use iced::widget::{text, Text};
use iced::{Color, Font};

/// Family name the bundled Lucide face registers under.
pub const FONT: Font = Font::with_name("lucide");

/// Icons the app uses, named after their Lucide glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    LayoutDashboard,
    Cpu,
    Package,
    Network,
    Radar,
    Bell,
    History,
    LayoutGrid,
    Settings,
    Info,
    ChevronsLeft,
    ChevronsRight,
    Minus,
    Square,
    Copy,
    X,
    Download,
    Trash,
    Pencil,
    CloudDownload,
    FileText,
    Usb,
    Microchip,
    MonitorCog,
    TriangleAlert,
    CircleHelp,
}

impl Icon {
    pub const ALL: [Icon; 26] = [
        Icon::LayoutDashboard,
        Icon::Cpu,
        Icon::Package,
        Icon::Network,
        Icon::Radar,
        Icon::Bell,
        Icon::History,
        Icon::LayoutGrid,
        Icon::Settings,
        Icon::Info,
        Icon::ChevronsLeft,
        Icon::ChevronsRight,
        Icon::Minus,
        Icon::Square,
        Icon::Copy,
        Icon::X,
        Icon::Download,
        Icon::Trash,
        Icon::Pencil,
        Icon::CloudDownload,
        Icon::FileText,
        Icon::Usb,
        Icon::Microchip,
        Icon::MonitorCog,
        Icon::TriangleAlert,
        Icon::CircleHelp,
    ];

    pub fn glyph(self) -> char {
        match self {
            Icon::LayoutDashboard => '\u{e1c1}',
            Icon::Cpu => '\u{e0a9}',
            Icon::Package => '\u{e129}',
            Icon::Network => '\u{e125}',
            Icon::Radar => '\u{e497}',
            Icon::Bell => '\u{e059}',
            Icon::History => '\u{e1f5}',
            Icon::LayoutGrid => '\u{e0ff}',
            Icon::Settings => '\u{e154}',
            Icon::Info => '\u{e0f9}',
            Icon::ChevronsLeft => '\u{e072}',
            Icon::ChevronsRight => '\u{e073}',
            Icon::Minus => '\u{e11c}',
            Icon::Square => '\u{e167}',
            Icon::Copy => '\u{e09e}',
            Icon::X => '\u{e1b2}',
            Icon::Download => '\u{e0b2}',
            Icon::Trash => '\u{e18e}',
            Icon::Pencil => '\u{e1f9}',
            Icon::CloudDownload => '\u{e089}',
            Icon::FileText => '\u{e0cc}',
            Icon::Usb => '\u{e356}',
            Icon::Microchip => '\u{e61a}',
            Icon::MonitorCog => '\u{e603}',
            Icon::TriangleAlert => '\u{e193}',
            Icon::CircleHelp => '\u{e082}',
        }
    }

    pub fn view<'a>(self, size: f32, color: Color) -> Text<'a> {
        text(self.glyph().to_string())
            .font(FONT)
            .size(size)
            .color(color)
            .center()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_icon_has_a_distinct_codepoint() {
        let codepoints: HashSet<char> = Icon::ALL.iter().map(|icon| icon.glyph()).collect();
        assert_eq!(codepoints.len(), Icon::ALL.len());
    }

    #[test]
    fn glyphs_are_in_the_private_use_area() {
        for icon in Icon::ALL {
            assert!(
                ('\u{e000}'..='\u{f8ff}').contains(&icon.glyph()),
                "{icon:?}"
            );
        }
    }
}
