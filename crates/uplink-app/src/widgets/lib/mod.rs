//! Pure widget models shared by the widget windows and the Widgets page: the tile catalogue,
//! the history seed mapping, the preview fixture, the feed reducer, the sparkline window and
//! the resource budget.

pub mod budget;
pub mod example_snapshot;
pub mod feed;
pub mod sparkline;
pub mod tile_seed;
pub mod tiles;

#[cfg(test)]
pub(crate) mod fixtures;
