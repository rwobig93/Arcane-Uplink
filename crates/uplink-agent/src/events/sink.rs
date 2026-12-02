//! [`EventSink`]: the non-blocking producer handle into the
//! [`super::EventsHub`], and [`EventDraft`], what a source emits.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use uplink_proto::events::{EventKind, SourceRef};
use uplink_proto::query::UnixMs;

/// Default queue depth between sources and the hub.
pub const DEFAULT_EVENT_QUEUE: usize = 256;

/// An event before settings, dedup and persistence. Criticality is not the
/// source's choice: the hub takes it from the machine-wide settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventDraft {
    pub kind: EventKind,
    pub ts_unix_ms: UnixMs,
    pub title: String,
    pub summary: String,
    pub details: Option<String>,
    pub source_ref: Option<SourceRef>,
    /// Repeats with the same key inside the hub's dedup window are dropped.
    pub dedup_key: Option<String>,
}

impl EventDraft {
    pub fn new(
        kind: EventKind,
        ts_unix_ms: UnixMs,
        title: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            ts_unix_ms,
            title: title.into(),
            summary: summary.into(),
            details: None,
            source_ref: None,
            dedup_key: None,
        }
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }

    pub fn with_source_ref(mut self, source_ref: SourceRef) -> Self {
        self.source_ref = Some(source_ref);
        self
    }

    pub fn with_dedup_key(mut self, dedup_key: impl Into<String>) -> Self {
        self.dedup_key = Some(dedup_key.into());
        self
    }
}

/// Never blocks the emitting task: when the hub's queue is full the draft is
/// dropped and counted (see [`EventSink::dropped`]).
#[derive(Debug, Clone)]
pub struct EventSink {
    tx: Option<mpsc::Sender<EventDraft>>,
    dropped: Arc<AtomicU64>,
}

impl EventSink {
    /// A sink and the receiver [`super::EventsHub::run`] drains.
    pub fn channel(capacity: usize) -> (Self, mpsc::Receiver<EventDraft>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (Self::new(tx), rx)
    }

    pub fn new(tx: mpsc::Sender<EventDraft>) -> Self {
        Self {
            tx: Some(tx),
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Sink with no hub attached; every draft is discarded.
    pub fn disconnected() -> Self {
        Self {
            tx: None,
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    /// `true` if the draft was queued.
    pub fn emit(&self, draft: EventDraft) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        match tx.try_send(draft) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// [`Self::emit`] for adapters that may produce nothing.
    pub fn try_emit(&self, draft: Option<EventDraft>) -> bool {
        draft.is_some_and(|draft| self.emit(draft))
    }

    /// Drafts dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> EventDraft {
        EventDraft::new(EventKind::DeviceAdded, 1, "Device added", "USB mouse")
    }

    #[test]
    fn a_full_queue_drops_and_counts_without_blocking() {
        let (sink, mut rx) = EventSink::channel(1);
        assert!(sink.emit(draft()));
        assert!(!sink.emit(draft()));
        assert!(!sink.clone().try_emit(Some(draft())));
        assert_eq!(sink.dropped(), 2, "clones share the counter");
        assert!(!sink.try_emit(None));
        assert_eq!(rx.try_recv().expect("queued"), draft());
    }

    #[test]
    fn closed_and_disconnected_sinks_discard_without_counting() {
        let (sink, rx) = EventSink::channel(4);
        drop(rx);
        assert!(!sink.emit(draft()));
        assert!(!EventSink::disconnected().emit(draft()));
        assert_eq!(sink.dropped(), 0);
    }

    #[test]
    fn builders_fill_the_optional_fields() {
        let draft = draft()
            .with_details("vid 046d")
            .with_source_ref(SourceRef::Device {
                device_id: "usb:1".into(),
            })
            .with_dedup_key("device:usb:1");
        assert_eq!(draft.details.as_deref(), Some("vid 046d"));
        assert_eq!(draft.dedup_key.as_deref(), Some("device:usb:1"));
        assert!(draft.source_ref.is_some());
    }
}
