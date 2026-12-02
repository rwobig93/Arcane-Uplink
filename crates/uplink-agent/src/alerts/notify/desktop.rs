//! Desktop toast notifier.
//!
//! Services/daemons cannot show OS toasts directly - there is no
//! interactive session to draw into. This notifier does **not** call any OS
//! notification API from the agent process; instead it publishes
//! `uplink_proto::alerts::{Topic::Toasts, Event::Toast}` over the existing
//! IPC channel (item 1-1) so every connected UI process shows it via
//! the UI host's native notifications (see `uplink_proto::alerts`'s module docs and
//! `docs/architecture/contracts.md`'s alerts row). Do not attempt direct
//! Windows toast APIs or `notify-send` here.
//!
//! No-UI-connected handling: [`ToastSink::publish`] returns `false` when
//! there is currently no UI session to deliver to (e.g. a `broadcast`
//! channel with zero receivers). That is treated as "dropped, logged" - not
//! a [`NotifierError`] - since it is not a delivery failure worth surfacing
//! through another channel; the alert itself is still recorded in the
//! `alerts` table regardless (see `crate::alerts::lifecycle`), so nothing is
//! lost, only the live toast.

use async_trait::async_trait;
use uplink_proto::alerts::ToastNotification;

use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::notify::{Notifier, NotifierError};

/// Abstraction over however the agent's IPC layer fans events out to
/// connected UI sessions (built in item 1-1, wired by the later integration
/// step) - keeps this module testable without a real transport. A
/// `tokio::sync::broadcast::Sender<Event>`-backed implementation (returning
/// `true` only when `send` finds at least one receiver) is the expected
/// production shape.
pub trait ToastSink: Send + Sync {
    /// Returns whether at least one UI session received the toast.
    fn publish(&self, toast: ToastNotification) -> bool;
}

pub struct DesktopToastNotifier {
    sink: std::sync::Arc<dyn ToastSink>,
}

impl DesktopToastNotifier {
    pub fn new(sink: std::sync::Arc<dyn ToastSink>) -> Self {
        Self { sink }
    }
}

#[async_trait]
impl Notifier for DesktopToastNotifier {
    async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
        let toast = ToastNotification {
            alert_id: event.alert_id,
            title: event.rule_name.clone(),
            body: event.summary.clone(),
            severity: event.severity,
            resolved: event.resolved,
        };
        if !self.sink.publish(toast) {
            tracing::debug!(
                alert_id = event.alert_id,
                "no UI connected to deliver desktop toast to; dropping"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::sync::Arc;

    #[derive(Default)]
    struct RecordingSink {
        sent: Mutex<Vec<ToastNotification>>,
        has_subscriber: bool,
    }

    impl ToastSink for RecordingSink {
        fn publish(&self, toast: ToastNotification) -> bool {
            self.sent.lock().push(toast);
            self.has_subscriber
        }
    }

    fn event() -> AlertEvent {
        super::super::test_support::sample_event()
    }

    #[tokio::test]
    async fn serialises_the_expected_ipc_toast_shape() {
        let sink = Arc::new(RecordingSink {
            has_subscriber: true,
            ..Default::default()
        });
        let notifier = DesktopToastNotifier::new(sink.clone());
        notifier.notify(&event()).await.expect("notify");

        let sent = sink.sent.lock();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].alert_id, event().alert_id);
        assert_eq!(sent[0].title, event().rule_name);
        assert_eq!(sent[0].body, event().summary);
        assert_eq!(sent[0].resolved, event().resolved);
    }

    #[tokio::test]
    async fn no_ui_connected_is_dropped_not_an_error() {
        let sink = Arc::new(RecordingSink {
            has_subscriber: false,
            ..Default::default()
        });
        let notifier = DesktopToastNotifier::new(sink.clone());
        let result = notifier.notify(&event()).await;
        assert!(result.is_ok());
        assert_eq!(sink.sent.lock().len(), 1, "still attempts publish once");
    }
}
