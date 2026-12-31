//! Shared `EvtQuery`/`EvtSubscribe` plumbing for the two event-log sources
//! read here: `MsiInstaller` (Application log, see [`super::msi_log`])
//! and `Microsoft-Windows-AppXDeployment-Server/Operational` (see
//! [`super::msix`]).
//!
//! Rendered events are handed on as raw XML strings; callers pick out the
//! handful of fields they need with the small extractors below rather than
//! pulling in a full XML parser dependency for a stable, well-known schema.

use std::sync::mpsc as std_mpsc;

use windows::core::PCWSTR;
use windows::Win32::System::EventLog::{
    EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender,
    EvtRenderEventXml, EvtSubscribe, EvtSubscribeActionDeliver, EvtSubscribeToFutureEvents,
    EVT_HANDLE, EVT_SUBSCRIBE_NOTIFY_ACTION,
};

use crate::error::SourceError;

/// One rendered event, kept as raw XML (see module doc for why).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedEvent {
    pub xml: String,
}

/// Queries `channel` for the most recent events (optionally matching an XPath
/// `filter`), newest first, up to `max`. Used for MSI/MSIX startup catch-up
/// reads; ongoing changes come from [`subscribe`].
pub fn query_recent(
    channel: &str,
    filter: Option<&str>,
    max: usize,
) -> Result<Vec<RenderedEvent>, SourceError> {
    let channel_w = to_wide(channel);
    let filter_w = filter.map(to_wide).unwrap_or_else(|| to_wide("*"));
    // SAFETY: both wide strings outlive the call; no session (local machine),
    // no bookmark.
    let handle = unsafe {
        EvtQuery(
            None,
            PCWSTR(channel_w.as_ptr()),
            PCWSTR(filter_w.as_ptr()),
            EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
        )
    }
    .map_err(|err| SourceError::Unavailable(err.to_string()))?;

    let events = drain(handle, max);
    // SAFETY: `handle` was returned by `EvtQuery` above and not used again.
    unsafe { EvtClose(handle) }.ok();
    events
}

fn drain(handle: EVT_HANDLE, max: usize) -> Result<Vec<RenderedEvent>, SourceError> {
    let mut out = Vec::new();
    let mut buffer = [0isize; 32];
    while out.len() < max {
        let mut returned = 0u32;
        // SAFETY: `buffer` is valid for `buffer.len()` entries; `handle` is a
        // live query/subscription result set.
        let result = unsafe { EvtNext(handle, &mut buffer, 0, 0, &mut returned) };
        if result.is_err() {
            break; // no more events (or a benign timeout) - stop, not an error
        }
        for &raw in &buffer[..returned as usize] {
            let event = EVT_HANDLE(raw);
            if let Some(xml) = render_xml(event) {
                out.push(RenderedEvent { xml });
            }
            // SAFETY: `event` is one of the handles just returned by
            // `EvtNext`, owned by us until closed.
            unsafe { EvtClose(event) }.ok();
            if out.len() >= max {
                break;
            }
        }
    }
    Ok(out)
}

fn render_xml(event: EVT_HANDLE) -> Option<String> {
    let mut used = 0u32;
    let mut property_count = 0u32;
    // SAFETY: first call with no buffer just asks for the required size.
    let _ = unsafe {
        EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            0,
            None,
            &mut used,
            &mut property_count,
        )
    };
    if used == 0 {
        return None;
    }
    let mut buffer = vec![0u8; used as usize];
    // SAFETY: `buffer` is `used` bytes, matching the size the previous call
    // reported.
    let result = unsafe {
        EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            buffer.len() as u32,
            Some(buffer.as_mut_ptr().cast()),
            &mut used,
            &mut property_count,
        )
    };
    if result.is_err() {
        return None;
    }
    let (prefix, wide, _) = unsafe { buffer.align_to::<u16>() };
    if !prefix.is_empty() {
        return None;
    }
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    Some(String::from_utf16_lossy(&wide[..end]))
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A live `EvtSubscribe` subscription. Rendered events are pushed to the
/// returned channel from an OS-managed callback thread until the
/// subscription is dropped.
pub struct EventSubscription {
    handle: EVT_HANDLE,
    // Boxed so the callback's raw `context` pointer stays valid until we
    // explicitly drop it in `Drop`.
    sender: *mut std_mpsc::Sender<RenderedEvent>,
}

// SAFETY: `EVT_HANDLE` and the boxed sender pointer are only ever touched
// through `&mut self`/`Drop` from whichever thread owns this value; the OS
// callback thread only reads the pointee via the raw pointer we hand it,
// never `self`. No field is ever mutated through a shared `&self`, so
// concurrent shared access (required for `Sync`) is also safe.
unsafe impl Send for EventSubscription {}
unsafe impl Sync for EventSubscription {}

impl EventSubscription {
    /// Subscribes to future events on `channel` (optionally matching an
    /// XPath `filter`).
    pub fn start(
        channel: &str,
        filter: Option<&str>,
    ) -> Result<(Self, std_mpsc::Receiver<RenderedEvent>), SourceError> {
        let (tx, rx) = std_mpsc::channel();
        let sender = Box::into_raw(Box::new(tx));

        let channel_w = to_wide(channel);
        let filter_w = filter.map(to_wide).unwrap_or_else(|| to_wide("*"));
        // SAFETY: `sender` is a valid, uniquely-owned pointer we keep alive
        // until `Drop`; the callback never outlives the subscription because
        // we close `handle` (which stops further callbacks) before freeing
        // it.
        let handle = unsafe {
            EvtSubscribe(
                None,
                None,
                PCWSTR(channel_w.as_ptr()),
                PCWSTR(filter_w.as_ptr()),
                None,
                Some(sender.cast()),
                Some(callback),
                EvtSubscribeToFutureEvents.0,
            )
        };
        let handle = match handle {
            Ok(handle) => handle,
            Err(err) => {
                // SAFETY: `sender` was never handed to the OS on this path.
                unsafe {
                    drop(Box::from_raw(sender));
                }
                return Err(SourceError::Unavailable(err.to_string()));
            }
        };

        Ok((Self { handle, sender }, rx))
    }
}

unsafe extern "system" fn callback(
    action: EVT_SUBSCRIBE_NOTIFY_ACTION,
    context: *const core::ffi::c_void,
    event: EVT_HANDLE,
) -> u32 {
    if action.0 != EvtSubscribeActionDeliver.0 {
        return 0; // EvtSubscribeActionError - nothing renderable
    }
    // SAFETY: `context` is the pointer `start` boxed and stored in `sender`,
    // valid for the subscription's lifetime.
    let sender = unsafe { &*(context as *const std_mpsc::Sender<RenderedEvent>) };
    if let Some(xml) = render_xml(event) {
        let _ = sender.send(RenderedEvent { xml });
    }
    0
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was returned by `EvtSubscribe` and not
        // closed elsewhere. Closing it first guarantees the callback can no
        // longer fire before we free `self.sender`.
        unsafe {
            let _ = EvtClose(self.handle);
            drop(Box::from_raw(self.sender));
        }
    }
}

/// Extracts `<EventID ...>NNNN</EventID>` from rendered XML.
pub fn extract_event_id(xml: &str) -> Option<u32> {
    extract_element_text(xml, "EventID")?.trim().parse().ok()
}

/// Extracts `<Level>N</Level>` (1 critical, 2 error, 3 warning, 4 information).
pub fn extract_level(xml: &str) -> Option<u32> {
    extract_element_text(xml, "Level")?.trim().parse().ok()
}

/// Extracts the `SystemTime` attribute of `<TimeCreated SystemTime="..."/>`
/// as Unix milliseconds.
pub fn extract_time_created_unix_ms(xml: &str) -> Option<i64> {
    let value = extract_attr(xml, "TimeCreated", "SystemTime")?;
    let parsed =
        time::OffsetDateTime::parse(&value, &time::format_description::well_known::Rfc3339).ok()?;
    Some(parsed.unix_timestamp() * 1000 + i64::from(parsed.millisecond()))
}

/// Extracts `<EventRecordID>NNNN</EventRecordID>` from rendered XML.
pub fn extract_record_id(xml: &str) -> Option<u64> {
    extract_element_text(xml, "EventRecordID")?
        .trim()
        .parse()
        .ok()
}

/// Extracts the `Name` attribute of `<Provider Name="..."/>`.
pub fn extract_provider(xml: &str) -> Option<String> {
    extract_attr(xml, "Provider", "Name")
}

/// Extracts `<Data Name="name">value</Data>` from the event's `EventData`.
/// `EvtRender` quotes attributes with `'`; both quote styles are accepted.
pub fn extract_named_data(xml: &str, name: &str) -> Option<String> {
    let start = xml
        .find(&format!("Name=\"{name}\""))
        .or_else(|| xml.find(&format!("Name='{name}'")))?;
    let tag_close = xml[start..].find('>')? + start + 1;
    let end = xml[tag_close..].find("</Data>")? + tag_close;
    Some(html_unescape(&xml[tag_close..end]))
}

/// Extracts every `<Data>...</Data>` value from the event's `EventData`, in
/// document order. Legacy providers logged through the classic Event Log API
/// (e.g. `MsiInstaller`) fill their message template's `%1`, `%2`, ...
/// placeholders positionally rather than with `Name=` attributes, so callers
/// that need those providers' payload use this instead of
/// [`extract_named_data`].
pub fn extract_all_data(xml: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Data") {
        let Some(tag_close) = rest[start..].find('>') else {
            break;
        };
        let tag_close = start + tag_close + 1;
        let Some(end) = rest[tag_close..].find("</Data>") else {
            break;
        };
        let end = tag_close + end;
        values.push(html_unescape(&rest[tag_close..end]));
        rest = &rest[end + "</Data>".len()..];
    }
    values
}

/// Extracts the hex text of a classic event's `<Binary>` data.
pub fn extract_binary(xml: &str) -> Option<String> {
    extract_element_text(xml, "Binary")
}

fn extract_element_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let tag_close = xml[start..].find('>')? + start + 1;
    let close_tag = format!("</{tag}>");
    let end = xml[tag_close..].find(&close_tag)? + tag_close;
    Some(html_unescape(&xml[tag_close..end]))
}

fn extract_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let tag_end = xml[start..].find('>')? + start;
    let element = &xml[start..tag_end];
    let needle = format!(" {attr}=");
    let quote_at = element.find(&needle)? + needle.len();
    let quote = element[quote_at..]
        .chars()
        .next()
        .filter(|c| *c == '"' || *c == '\'')?;
    let attr_start = quote_at + 1;
    let attr_end = element[attr_start..].find(quote)? + attr_start;
    Some(html_unescape(&element[attr_start..attr_end]))
}

fn html_unescape(value: &str) -> String {
    value
        .replace("&#xD;", "\r")
        .replace("&#xA;", "\n")
        .replace("&#x9;", "\t")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<Event><System><EventID>11707</EventID><TimeCreated SystemTime="2024-03-05T10:15:30.1234567Z"/></System><EventData><Data Name="Product">My App</Data><Data Name="ProductVersion">1.2.3</Data></EventData></Event>"#;

    #[test]
    fn extracts_event_id() {
        assert_eq!(extract_event_id(SAMPLE), Some(11707));
    }

    #[test]
    fn extracts_level() {
        assert_eq!(extract_level("<System><Level>3</Level></System>"), Some(3));
        assert_eq!(extract_level(SAMPLE), None);
    }

    #[test]
    fn extracts_time_created() {
        let ms = extract_time_created_unix_ms(SAMPLE).unwrap();
        assert_eq!(ms / 1000, 1_709_633_730);
    }

    #[test]
    fn extracts_named_data_fields() {
        assert_eq!(
            extract_named_data(SAMPLE, "Product").as_deref(),
            Some("My App")
        );
        assert_eq!(
            extract_named_data(SAMPLE, "ProductVersion").as_deref(),
            Some("1.2.3")
        );
        assert_eq!(extract_named_data(SAMPLE, "Missing"), None);
    }

    #[test]
    fn extracts_positional_data_values_in_order() {
        let xml = r#"<EventData><Data>My App</Data><Data>1.0.0</Data><Data>0</Data></EventData>"#;
        assert_eq!(
            extract_all_data(xml),
            vec!["My App".to_string(), "1.0.0".into(), "0".into()]
        );
    }

    #[test]
    fn accepts_single_quoted_attributes_as_rendered_by_evt_render() {
        let xml = "<Event><System><Provider Name='Application Error' Guid='{a0e9}'/><EventID>1000</EventID><TimeCreated SystemTime='2024-03-05T10:15:30.1234567Z'/><EventRecordID>309721</EventRecordID></System><EventData><Data Name='AppName'>app.exe</Data></EventData></Event>";
        assert_eq!(extract_provider(xml).as_deref(), Some("Application Error"));
        assert_eq!(extract_record_id(xml), Some(309_721));
        assert_eq!(
            extract_time_created_unix_ms(xml).map(|ms| ms / 1000),
            Some(1_709_633_730)
        );
        assert_eq!(
            extract_named_data(xml, "AppName").as_deref(),
            Some("app.exe")
        );
    }

    #[test]
    fn unescapes_entities_in_extracted_text() {
        let xml = r#"<Data Name="n">Tom &amp; Jerry &quot;show&quot;</Data>"#;
        assert_eq!(
            extract_named_data(xml, "n").as_deref(),
            Some("Tom & Jerry \"show\"")
        );
    }
}
