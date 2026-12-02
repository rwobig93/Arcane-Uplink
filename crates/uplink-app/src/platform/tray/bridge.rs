//! Funnels tray and menu callbacks (arbitrary threads) into one channel that an iced
//! `Subscription` drains on the daemon loop.

use std::sync::{Mutex, OnceLock};

use iced::futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use iced::futures::{Stream, StreamExt};
use iced::Subscription;
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
use uplink_host::startup::{TrayButton, TrayButtonState};

/// Menu item ids; the menu in `handle.rs` is built from the same constants.
pub mod ids {
    pub const SHOW: &str = "show";
    pub const HIDE: &str = "hide";
    pub const QUIT: &str = "quit";
    pub const WIDGETS_TOGGLE: &str = "widgets-toggle";
    pub const QUICK_STATS: &str = "quick-stats";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeEvent {
    Click {
        button: TrayButton,
        state: TrayButtonState,
    },
    Menu(String),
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

fn button(button: MouseButton) -> TrayButton {
    match button {
        MouseButton::Left => TrayButton::Left,
        MouseButton::Right => TrayButton::Right,
        MouseButton::Middle => TrayButton::Middle,
    }
}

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
    pub fn install_handlers() {
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: b,
                button_state,
                ..
            } = event
            {
                Bridge::send(BridgeEvent::Click {
                    button: button(b),
                    state: state(button_state),
                });
            }
        }));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
            Bridge::send(BridgeEvent::Menu(event.id.0));
        })));
    }

    /// Subscription over the channel receiver. `Subscription::run` takes a plain `fn`, so the
    /// receiver lives in a process-wide slot and can be handed out once.
    pub fn subscription() -> Subscription<BridgeEvent> {
        Subscription::run(Self::stream)
    }

    fn stream() -> impl Stream<Item = BridgeEvent> {
        let rx = channel().rx.lock().expect("bridge receiver lock").take();
        iced::futures::stream::iter(rx).flatten()
    }
}
