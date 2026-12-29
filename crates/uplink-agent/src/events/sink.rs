//! [`EventSink`]: the non-blocking producer handle into the
//! [`super::EventsHub`], and [`EventDraft`], what a source emits.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use uplink_collectors::service::Pacer;
use uplink_proto::events::{limits, Criticality, EventField, EventKind, SourceRef};
use uplink_proto::query::UnixMs;

/// Default queue depth between sources and the hub.
pub const DEFAULT_EVENT_QUEUE: usize = 1024;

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
    /// Structured facts; filled through [`EventDraft::with_field`], which
    /// enforces the [`limits`].
    pub fields: Vec<EventField>,
    /// Absolute local path the event concerns; see [`EventDraft::with_path`].
    pub path: Option<String>,
    /// The event is about a system process, which the hub may drop by
    /// setting. Not stored.
    pub system_process: bool,
    /// The highest criticality this draft may be recorded at, below the
    /// kind setting. Not stored.
    pub criticality_cap: Option<Criticality>,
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
            fields: Vec::new(),
            path: None,
            system_process: false,
            criticality_cap: None,
        }
    }

    /// Adds one field. Empty values, keys that are empty or longer than
    /// [`limits::MAX_FIELD_KEY_BYTES`], and fields past
    /// [`limits::MAX_FIELDS`] are skipped; values over
    /// [`limits::MAX_FIELD_VALUE_BYTES`] are cut on a character boundary and
    /// end in `...`.
    pub fn with_field(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let mut value = value.into();
        if value.is_empty()
            || key.is_empty()
            || key.len() > limits::MAX_FIELD_KEY_BYTES
            || self.fields.len() >= limits::MAX_FIELDS
        {
            return self;
        }
        if value.len() > limits::MAX_FIELD_VALUE_BYTES {
            const ELLIPSIS: &str = "...";
            let mut end = limits::MAX_FIELD_VALUE_BYTES - ELLIPSIS.len();
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            value.truncate(end);
            value.push_str(ELLIPSIS);
        }
        self.fields.push(EventField { key, value });
        self
    }

    /// [`Self::with_field`] for each pair.
    pub fn with_fields<K, V>(self, fields: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        fields
            .into_iter()
            .fold(self, |draft, (key, value)| draft.with_field(key, value))
    }

    /// Sets the local path. Empty paths and paths longer than
    /// [`limits::MAX_PATH_BYTES`] are ignored.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        let path = path.into();
        if !path.is_empty() && path.len() <= limits::MAX_PATH_BYTES {
            self.path = Some(path);
        }
        self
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

    pub fn with_system_process(mut self, system_process: bool) -> Self {
        self.system_process = system_process;
        self
    }

    /// Records the draft at most at `cap`, whatever its kind setting says;
    /// a disabled kind still records nothing.
    pub fn with_criticality_cap(mut self, cap: Criticality) -> Self {
        self.criticality_cap = Some(cap);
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

    /// [`Self::try_emit`] for one draft of a burst, once `pacer` finds room.
    pub async fn try_emit_paced(&self, draft: Option<EventDraft>, pacer: &mut Pacer) -> bool {
        let Some(draft) = draft else {
            return false;
        };
        if let Some(tx) = &self.tx {
            pacer.room_in(tx).await;
        }
        self.emit(draft)
    }

    /// Drafts dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// The shared counter behind [`Self::dropped`], for a consumer that must
    /// not hold a sender (which would keep the queue open).
    pub fn drop_counter(&self) -> Arc<AtomicU64> {
        self.dropped.clone()
    }
}

/// Reports growth of an [`EventSink`] drop counter; call [`Self::report`] on
/// a timer to log at most once per call, and only when it increased.
pub(crate) struct DropLog {
    counter: Arc<AtomicU64>,
    reported: u64,
}

impl DropLog {
    pub(crate) fn new(counter: Arc<AtomicU64>) -> Self {
        Self {
            counter,
            reported: 0,
        }
    }

    /// Logs and returns the number of drafts dropped since the last report.
    pub(crate) fn report(&mut self) -> u64 {
        let total = self.counter.load(Ordering::Relaxed);
        let new = total.saturating_sub(self.reported);
        if new > 0 {
            tracing::warn!(new, total, "event queue full, drafts dropped");
            self.reported = total;
        }
        new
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
    fn the_drop_log_reports_only_growth() {
        let (sink, _rx) = EventSink::channel(1);
        let mut log = DropLog::new(sink.drop_counter());
        assert_eq!(log.report(), 0);
        sink.emit(draft());
        sink.emit(draft());
        sink.emit(draft());
        assert_eq!(log.report(), 2);
        assert_eq!(log.report(), 0);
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

    #[test]
    fn fields_skip_empty_values_and_cap_the_count() {
        let filtered = draft()
            .with_field("exe_path", "")
            .with_field("", "x")
            .with_field("k".repeat(limits::MAX_FIELD_KEY_BYTES + 1), "x")
            .with_field("pid", "42");
        assert_eq!(filtered.fields, vec![EventField::new("pid", "42")]);

        let many = draft().with_fields((0..40).map(|i| (format!("k{i}"), "v")));
        assert_eq!(many.fields.len(), limits::MAX_FIELDS);
        assert_eq!(many.fields[0].key, "k0");
    }

    #[test]
    fn long_values_are_cut_on_a_char_boundary_with_an_ellipsis() {
        let value = "é".repeat(limits::MAX_FIELD_VALUE_BYTES);
        let draft = draft().with_field("x", value);
        let stored = &draft.fields[0].value;
        assert!(stored.len() <= limits::MAX_FIELD_VALUE_BYTES);
        assert!(stored.ends_with("..."));
        assert!(stored.starts_with('é'));

        let exact = "a".repeat(limits::MAX_FIELD_VALUE_BYTES);
        assert_eq!(
            draft_with(&exact).fields[0].value,
            exact,
            "a value at the limit is kept whole"
        );
    }

    fn draft_with(value: &str) -> EventDraft {
        draft().with_field("x", value)
    }

    #[test]
    fn path_is_kept_unless_empty_or_too_long() {
        assert_eq!(
            draft().with_path("/opt/app").path.as_deref(),
            Some("/opt/app")
        );
        assert!(draft().with_path("").path.is_none());
        assert!(draft()
            .with_path("p".repeat(limits::MAX_PATH_BYTES + 1))
            .path
            .is_none());
    }
}
