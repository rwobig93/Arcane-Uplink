//! Compact vertical: the compact values stacked in a narrow column.

use iced::Size;

use super::strip::{StripDirection, StripSpec};
use super::tile::TileSize;
use crate::widgets::lib::tiles::COMPACT_DEFAULT_TILE_IDS;

/// Comfortably fits the four default tiles stacked.
pub const MIN_SIZE: Size = Size::new(140.0, 260.0);

pub const SPEC: StripSpec = StripSpec {
    defaults: &COMPACT_DEFAULT_TILE_IDS,
    include_disks: false,
    direction: StripDirection::Column,
    size: TileSize::Compact,
};
