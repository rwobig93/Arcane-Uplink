//! Desktop widget windows.
//!
//! Each configured widget runs in its own frameless window fed only by the host's widget
//! broadcast; widget windows never call the agent or open pillar subscriptions themselves.
//! Two kinds are exceptions and do not keep the broadcast running. The network map draws the Network screen's shared
//! live feed ([`crate::features::network::SharedLiveFeed`]), whose one subscription the screen
//! keeps open while a map shows. The memory grid needs the memory breakdown, which the broadcast
//! does not carry, so [`memory_feed`] polls for it while a memory widget shows.
//! The host [`uplink_host::widgets::WidgetManager`] owns config, modes and visibility and
//! drives windows through [`host::QueuedWindowHost`]; [`Runtime`] turns its queued calls into
//! window tasks after every update.
//!
//! - [`kind`]: the widget kinds and their sizes and capabilities.
//! - [`bodies`]: what each kind draws, plus single-tile previews for the Widgets page.
//! - [`lib`]: the tile catalogue, seed mapping, preview fixture, feed reducer and budget.
//! - [`memory_feed`]: the on-demand memory poll shared by all memory widgets.
//! - [`window`]: one window's settings, layering, geometry and frame.
//! - [`menu`]: the right-click menu and the click-through confirmation.

pub mod bodies;
pub mod host;
pub mod kind;
pub mod layout;
pub mod lib;
pub mod memory_feed;
pub mod menu;
pub mod runtime;
pub mod window;

use iced::window::Direction;
use iced::Point;
use uplink_host::widgets::{WidgetFeed, WidgetMode};

pub use self::host::WidgetsHandle;
pub use self::kind::WidgetKind;
pub use self::runtime::Runtime;

#[derive(Debug, Clone)]
pub enum Message {
    /// A frame of the host broadcast.
    Feed(WidgetFeed),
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
    /// The work area of a widget window after it was opened or the interface scale changed.
    Area(String, window::WorkArea),
    /// Outcome of attaching a window to the desktop layer.
    LayerApplied {
        id: String,
        result: Result<(), String>,
    },
    /// Requests only the shell can serve: popups and the main window.
    Menu(MenuRequest),
    /// "Refresh now" from a widget's menu.
    Refresh(String),
    /// The "Refreshed" note of a widget ran out; `u64` tells repeated refreshes apart.
    NoticeExpired(String, u64),
    SetMode(String, WidgetMode),
    SetClickThrough {
        id: String,
        enabled: bool,
    },
    SetSmoothAnimations {
        id: String,
        enabled: bool,
    },
    /// Makes every click-through widget interactive again (the tray's way back).
    ClearClickThrough,
    /// The memory widgets' timer.
    MemoryPoll,
    /// The answer to the one memory request in flight.
    MemoryLoaded(Result<bodies::memory_grid::MemoryReading, String>),
}

/// What a widget asks the shell for.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuRequest {
    /// A right press at `local`, in the widget window's coordinates.
    Open { id: String, local: Point },
    /// Asks before turning click-through on for the first time this session.
    ConfirmClickThrough { id: String, local: Point },
    /// Shows the main window on the Widgets page.
    OpenSettings,
}

/// The window events the widget runtime follows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowEvent {
    Moved(Point),
    Resized(iced::Size),
    /// The system scale changed.
    Rescaled,
    CloseRequested,
    Closed,
}
