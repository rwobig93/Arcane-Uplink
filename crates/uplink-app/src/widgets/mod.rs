//! Desktop widget windows.
//!
//! Each configured widget runs in its own frameless window fed only by the host's widget
//! broadcast; widget windows never call the agent or open pillar subscriptions themselves.
//! The host [`uplink_host::widgets::WidgetManager`] owns config, modes and visibility and
//! drives windows through [`host::QueuedWindowHost`]; [`Runtime`] turns its queued calls into
//! window tasks after every update.
//!
//! - [`kind`]: the widget kinds and their sizes and capabilities.
//! - [`bodies`]: what each kind draws, plus single-tile previews for the Widgets page.
//! - [`lib`]: the tile catalogue, seed mapping, preview fixture, feed reducer and budget.
//! - [`window`]: one window's settings, layering, geometry and frame.

pub mod bodies;
pub mod host;
pub mod kind;
pub mod layout;
pub mod lib;
pub mod runtime;
pub mod window;

use std::time::Instant;

use iced::window::Direction;
use iced::Point;
use uplink_host::widgets::WidgetFeed;

pub use self::host::WidgetsHandle;
pub use self::kind::WidgetKind;
pub use self::runtime::Runtime;

#[derive(Debug, Clone)]
pub enum Message {
    /// A frame of the host broadcast.
    Feed(WidgetFeed),
    /// An animation frame while something eases.
    Frame(Instant),
    /// A move, resize or close of some window.
    Window(iced::window::Id, WindowEvent),
    Drag(String),
    Resize(String, Direction),
    /// The close button.
    Close(String),
    ToggleExpand(String),
    Expand {
        id: String,
        position: Option<Point>,
        area: Option<window::WorkArea>,
    },
    /// Outcome of attaching a window to the desktop layer.
    LayerApplied {
        id: String,
        result: Result<(), String>,
    },
}

/// The window events the widget runtime follows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowEvent {
    Moved(Point),
    Resized(iced::Size),
    CloseRequested,
    Closed,
}
