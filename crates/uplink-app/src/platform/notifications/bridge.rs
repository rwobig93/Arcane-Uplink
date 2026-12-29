//! Funnels notification activations (raised on OS callback threads) into one process-wide
//! channel that an iced `Subscription` drains.

use std::sync::{Mutex, OnceLock, PoisonError};

use iced::futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use iced::futures::{Stream, StreamExt};
use iced::Subscription;

use crate::features::Route;
use crate::platform::wayland_activation::ActivationToken;

/// A notification was clicked; `target` is the route it asked for, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    pub target: Option<Route>,
    /// What the desktop sent with the click to raise a window with.
    pub token: Option<ActivationToken>,
}

struct Channel {
    tx: UnboundedSender<Activation>,
    rx: Mutex<Option<UnboundedReceiver<Activation>>>,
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
    /// Safe to call from any thread.
    pub fn send(activation: Activation) {
        let _ = channel().tx.unbounded_send(activation);
    }

    /// `Subscription::run` takes a plain `fn`, so the receiver lives in a process-wide slot and
    /// is handed out once.
    pub fn subscription() -> Subscription<Activation> {
        Subscription::run(Self::stream)
    }

    fn stream() -> impl Stream<Item = Activation> {
        let rx = channel()
            .rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        iced::futures::stream::iter(rx).flatten()
    }
}
