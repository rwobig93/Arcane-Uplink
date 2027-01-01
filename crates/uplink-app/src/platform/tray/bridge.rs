//! Funnels tray and menu callbacks (arbitrary threads) into one channel that an iced
//! `Subscription` drains on the daemon loop.

use std::sync::{Mutex, OnceLock, PoisonError};

use crate::platform::wayland_activation::ActivationToken;
use crate::shell::popup::{ScreenPoint, ScreenRect};
use iced::futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use iced::futures::{Stream, StreamExt};
use iced::Subscription;
#[cfg(windows)]
use tray_icon::menu::MenuEvent;
#[cfg(windows)]
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
use uplink_host::startup::{TrayButton, TrayButtonState};

/// Ids of the actions the tray handles itself; `menu.rs` attaches them to its entries.
pub mod ids {
    pub const SHOW: &str = "show";
    pub const HIDE: &str = "hide";
    pub const QUIT: &str = "quit";
    pub const WIDGETS_TOGGLE: &str = "widgets-toggle";
    pub const EVENTS: &str = "events";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeEvent {
    Click {
        button: TrayButton,
        state: TrayButtonState,
        position: ScreenPoint,
        rect: ScreenRect,
        token: Option<ActivationToken>,
    },
    Menu {
        id: String,
        token: Option<ActivationToken>,
    },
    /// The tray failed or ended after it had been reported as created.
    #[cfg(not(windows))]
    Lost(String),
}

struct Channel {
    tx: UnboundedSender<BridgeEvent>,
    rx: Mutex<Option<UnboundedReceiver<BridgeEvent>>>,
}

fn channel() -> &'static Channel {
    static CHANNEL: OnceLock<Channel> = OnceLock::new();
    CHANNEL.get_or_init(|| {
        let (tx, rx) = unbounded();
        Channel {
            tx,
            rx: Mutex::new(Some(rx)),
        }
    })
}

#[cfg(windows)]
fn button(button: MouseButton) -> TrayButton {
    match button {
        MouseButton::Left => TrayButton::Left,
        MouseButton::Right => TrayButton::Right,
        MouseButton::Middle => TrayButton::Middle,
    }
}

#[cfg(windows)]
fn state(state: MouseButtonState) -> TrayButtonState {
    match state {
        MouseButtonState::Up => TrayButtonState::Up,
        MouseButtonState::Down => TrayButtonState::Down,
    }
}

pub struct Bridge;

impl Bridge {
    pub fn send(event: BridgeEvent) {
        let _ = channel().tx.unbounded_send(event);
    }

    /// Routes tray-icon and menu callbacks into the channel. Call before creating the tray.
    #[cfg(windows)]
    pub fn install_handlers() {
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: b,
                button_state,
                position,
                rect,
                ..
            } = event
            {
                Bridge::send(BridgeEvent::Click {
                    button: button(b),
                    state: state(button_state),
                    position: ScreenPoint::rounded(position.x, position.y),
                    rect: ScreenRect::rounded(
                        rect.position.x,
                        rect.position.y,
                        rect.size.width,
                        rect.size.height,
                    ),
                    token: None,
                });
            }
        }));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
            Bridge::send(BridgeEvent::Menu {
                id: event.id.0,
                token: None,
            });
        })));
    }

    /// Subscription over the channel receiver. `Subscription::run` takes a plain `fn`, so the
    /// receiver lives in a process-wide slot and can be handed out once.
    pub fn subscription() -> Subscription<BridgeEvent> {
        Subscription::run(Self::stream)
    }

    fn stream() -> impl Stream<Item = BridgeEvent> {
        let rx = channel()
            .rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        iced::futures::stream::iter(rx).flatten()
    }
}
