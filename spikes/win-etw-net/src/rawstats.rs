//! Raw `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)` call to read `EventsLost` /
//! `RealTimeBuffersLost` / `LogBuffersLost` / `BuffersWritten`.
//!
//! ferrisetw 1.2.0 does **not** expose these fields on any public type: its
//! `EventTraceProperties` wrapper (`native::etw_types::EventTraceProperties`)
//! only exposes `name()` / `trace_name_array()` / `as_mut_ptr()`, and
//! `control_trace()` is `pub(crate)`-only, used solely to implement `stop()`.
//! So the collector - and this spike - has to make its own
//! `ControlTraceW(EVENT_TRACE_CONTROL_QUERY)` call, independent of the
//! `ferrisetw` session object, identifying the session by name. This is a
//! documented, supported Win32 API; it just isn't wrapped by ferrisetw yet.

use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::System::Diagnostics::Etw::{
    ControlTraceW, CONTROLTRACE_HANDLE, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_PROPERTIES,
};

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct SessionStats {
    pub events_lost: u32,
    pub real_time_buffers_lost: u32,
    pub log_buffers_lost: u32,
    pub buffers_written: u32,
    pub number_of_buffers: u32,
}

#[repr(C)]
struct PropsWithName {
    props: EVENT_TRACE_PROPERTIES,
    name: [u16; 260],
}

/// Queries live stats for a running real-time session, by name.
pub fn query_session_stats(trace_name: &str) -> Result<SessionStats, String> {
    let mut pw: PropsWithName = unsafe { std::mem::zeroed() };
    pw.props.Wnode.BufferSize = std::mem::size_of::<PropsWithName>() as u32;
    pw.props.LoggerNameOffset = std::mem::offset_of!(PropsWithName, name) as u32;

    let wide: Vec<u16> = trace_name.encode_utf16().chain(std::iter::once(0)).collect();

    let ret = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            PCWSTR(wide.as_ptr()),
            &mut pw.props as *mut _,
            EVENT_TRACE_CONTROL_QUERY,
        )
    };

    if ret.is_err() {
        return Err(format!("ControlTraceW(QUERY) failed: {ret:?}"));
    }

    Ok(SessionStats {
        events_lost: pw.props.EventsLost,
        real_time_buffers_lost: pw.props.RealTimeBuffersLost,
        log_buffers_lost: pw.props.LogBuffersLost,
        buffers_written: pw.props.BuffersWritten,
        number_of_buffers: pw.props.NumberOfBuffers,
    })
}
