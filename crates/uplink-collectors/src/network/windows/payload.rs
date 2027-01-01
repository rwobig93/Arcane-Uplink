//! Borrowed access to an ETW record's payload, which ferrisetw keeps private.

use ferrisetw::EventRecord;
use windows::Win32::System::Diagnostics::Etw::EVENT_RECORD;

// `EventRecord` holds an `EVENT_RECORD` by value, so equal sizes leave no room
// for another field or for an offset: the cast below then points at that
// record. A ferrisetw that stores anything else fails to compile here.
const _: () = {
    assert!(std::mem::size_of::<EventRecord>() == std::mem::size_of::<EVENT_RECORD>());
    assert!(std::mem::align_of::<EventRecord>() == std::mem::align_of::<EVENT_RECORD>());
};

/// The event's payload (`UserData`), empty when the record has none. Borrowed
/// from `record`, so it cannot outlive the callback that received it.
pub(super) fn user_data(record: &EventRecord) -> &[u8] {
    // SAFETY: ferrisetw's `EventRecord` is a `#[repr(transparent)]` wrapper
    // over `EVENT_RECORD`, a `#[repr(C)]` Windows struct with the same
    // definition in the `windows` version ferrisetw uses and in ours; size and
    // alignment are asserted above. The reference is shared, points at an
    // initialised record and keeps `record`'s lifetime.
    let raw = unsafe { &*std::ptr::from_ref(record).cast::<EVENT_RECORD>() };
    let data = raw.UserData.cast_const().cast::<u8>();
    let len = usize::from(raw.UserDataLength);
    if data.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: safe code only gets an `EventRecord` by reference from
    // ferrisetw's callback. ETW then guarantees `UserDataLength` readable bytes
    // at `UserData` that stay unchanged until the callback returns, and the
    // slice is bound to `record`, which cannot outlive the callback. `u8` has
    // no alignment or validity requirement and the length is at most 65,535.
    unsafe { std::slice::from_raw_parts(data, len) }
}

/// An in-memory record for tests, readable by [`user_data`], ferrisetw and TDH
/// without an ETW session.
#[cfg(test)]
pub(super) struct SyntheticRecord {
    raw: EVENT_RECORD,
    /// Owns the bytes `raw.UserData` points at; never changed after creation.
    _payload: Vec<u8>,
}

#[cfg(test)]
impl SyntheticRecord {
    pub(super) fn new(
        provider: u128,
        event_id: u16,
        version: u8,
        header_pid: u32,
        payload: Vec<u8>,
    ) -> Self {
        use windows::Win32::System::Diagnostics::Etw::EVENT_HEADER_FLAG_64_BIT_HEADER;

        let mut raw = EVENT_RECORD::default();
        raw.EventHeader.Size = std::mem::size_of_val(&raw.EventHeader) as u16;
        raw.EventHeader.Flags = EVENT_HEADER_FLAG_64_BIT_HEADER as u16;
        raw.EventHeader.ProviderId = windows::core::GUID::from_u128(provider);
        raw.EventHeader.ProcessId = header_pid;
        raw.EventHeader.EventDescriptor.Id = event_id;
        raw.EventHeader.EventDescriptor.Version = version;
        raw.UserData = payload.as_ptr().cast_mut().cast();
        raw.UserDataLength = u16::try_from(payload.len()).expect("payload fits an ETW event");
        Self {
            raw,
            _payload: payload,
        }
    }

    pub(super) fn record(&self) -> &EventRecord {
        // SAFETY: the same layout argument as in `user_data`, in the other
        // direction. `UserData` points into `_payload`, which lives as long as
        // `self` and is never modified.
        unsafe { &*std::ptr::from_ref(&self.raw).cast::<EventRecord>() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cast_reads_the_record_ferrisetw_reports() {
        let bytes: Vec<u8> = (1..=40).collect();
        let synthetic = SyntheticRecord::new(0x1234_5678, 11, 3, 4_812, bytes.clone());
        let record = synthetic.record();
        assert_eq!(record.event_id(), 11);
        assert_eq!(record.version(), 3);
        assert_eq!(record.process_id(), 4_812);
        assert_eq!(user_data(record), bytes);
    }

    #[test]
    fn a_record_without_payload_gives_an_empty_slice() {
        let mut synthetic = SyntheticRecord::new(1, 11, 0, 4, vec![7; 8]);
        synthetic.raw.UserDataLength = 0;
        assert!(user_data(synthetic.record()).is_empty());
        synthetic.raw.UserDataLength = 8;
        synthetic.raw.UserData = std::ptr::null_mut();
        assert!(user_data(synthetic.record()).is_empty());
    }
}
