//! Funnels tray, menu and notification callbacks (arbitrary threads) into one channel that an
//! iced `Subscription` drains on the daemon loop.

use std::sync::{Arc, Mutex, OnceLock};

use iced::futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use iced::futures::{Stream, StreamExt};
use iced::Subscription;
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

/// Menu item ids; the menu in `tray.rs` is built from the same constants.
pub mod ids {
    pub const SHOW: &str = "show";
    pub const HIDE: &str = "hide";
    pub const QUIT: &str = "quit";
    pub const WIDGETS: &str = "widgets";
    pub const QUICK_STATS: &str = "quick-stats";
    pub const COUNT_UP: &str = "count-up";
    pub const COUNT_RESET: &str = "count-reset";
    pub const TEST_TOAST: &str = "test-toast";
    pub const CLOSE_WINDOW: &str = "close-window";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeEvent {
    TrayLeftClick,
    TrayDoubleClick,
    Menu(String),
    NotificationActivated(Option<String>),
    NotificationDismissed,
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

pub struct Bridge;

impl Bridge {
    pub fn send(event: BridgeEvent) {
        let _ = channel().tx.unbounded_send(event);
    }

    /// Routes tray-icon and menu callbacks into the channel. Call before creating the tray.
    pub fn install_tray_handlers() {
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => Bridge::send(BridgeEvent::TrayLeftClick),
            TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                Bridge::send(BridgeEvent::TrayDoubleClick);
            }
            _ => {}
        }));
        MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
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
