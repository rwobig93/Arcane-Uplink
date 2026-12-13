//! Opens Windows Event Viewer on one event through a generated custom view file.

use super::ShellActionError;

/// One event: `EventRecordID` is only unique within its channel, so both are required.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventViewerTarget {
    pub channel: String,
    pub record_id: u64,
    window: Option<TimeWindow>,
}

/// A span of Unix seconds the custom view filters on instead of the record id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TimeWindow {
    from: i64,
    to: i64,
}

impl EventViewerTarget {
    pub fn new(channel: impl Into<String>, record_id: u64) -> Self {
        Self {
            channel: channel.into(),
            record_id,
            window: None,
        }
    }

    /// Filters the view to the channel's events within `half_width_secs` of `unix_secs`
    /// instead of one record id, for when the record id selection is not honoured.
    pub fn with_time_window(mut self, unix_secs: i64, half_width_secs: i64) -> Self {
        self.window = Some(TimeWindow {
            from: unix_secs.saturating_sub(half_width_secs),
            to: unix_secs.saturating_add(half_width_secs),
        });
        self
    }

    fn predicate(&self) -> String {
        match self.window {
            None => format!("*[System[(EventRecordID={})]]", self.record_id),
            Some(window) => format!(
                "*[System[TimeCreated[@SystemTime&gt;='{}' and @SystemTime&lt;='{}']]]",
                Self::system_time(window.from),
                Self::system_time(window.to)
            ),
        }
    }

    /// The `SystemTime` attribute form event queries compare against (UTC, millisecond).
    fn system_time(unix_secs: i64) -> String {
        use time::format_description::well_known::Rfc3339;
        time::OffsetDateTime::from_unix_timestamp(unix_secs)
            .ok()
            .and_then(|at| at.format(&Rfc3339).ok())
            .map(|text| text.replace('Z', ".000Z"))
            .unwrap_or_default()
    }

    /// The custom view definition selecting this one event.
    pub fn view_xml(&self) -> String {
        let channel = Self::escape(&self.channel);
        format!(
            "<ViewerConfig><QueryConfig><QueryParams><UserQuery /></QueryParams>\
             <QueryNode><Name>Arcane Uplink event</Name><QueryList>\
             <Query Id=\"0\" Path=\"{channel}\">\
             <Select Path=\"{channel}\">{predicate}</Select>\
             </Query></QueryList></QueryNode></QueryConfig></ViewerConfig>",
            predicate = self.predicate()
        )
    }

    fn escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                c if c.is_control() => {}
                c => out.push(c),
            }
        }
        out
    }

    #[cfg(windows)]
    pub(super) fn open(&self) -> Result<(), ShellActionError> {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let file = self.write_view_file()?;
        // Event Viewer's manifest requires elevation, which `CreateProcess` refuses (error
        // 740); the shell verb shows the UAC prompt instead. The path is quoted so a
        // profile path with spaces stays one argument.
        let parameters = HSTRING::from(format!("/v:\"{}\"", file.display()));
        // SAFETY: every string argument is a valid NUL-terminated wide string that outlives
        // the call; no window handle or directory is passed.
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("eventvwr.exe"),
                &parameters,
                None,
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success; anything else is an error code.
        let code = result.0 as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(ShellActionError::Launch(format!(
                "Event Viewer did not start (code {code})"
            )))
        }
    }

    #[cfg(not(windows))]
    pub(super) fn open(&self) -> Result<(), ShellActionError> {
        Err(ShellActionError::Unsupported(
            "Event Viewer is Windows only",
        ))
    }

    #[cfg(windows)]
    fn write_view_file(&self) -> Result<std::path::PathBuf, ShellActionError> {
        use std::hash::Hasher;
        use std::time::{Duration, SystemTime};

        let launch = |error: std::io::Error| ShellActionError::Launch(error.to_string());
        let dir = dirs::data_local_dir()
            .ok_or_else(|| ShellActionError::Launch("no per-user data folder".into()))?
            .join(crate::paths::APP_IDENTIFIER)
            .join("eventviewer");
        std::fs::create_dir_all(&dir).map_err(launch)?;

        // Old view files are only clutter once Event Viewer has read them.
        let cutoff = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let old = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|modified| modified < cutoff);
                if old {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.hash_into(&mut hasher);
        let file = dir.join(format!("view-{:016x}.xml", hasher.finish()));
        std::fs::write(&file, self.view_xml()).map_err(launch)?;
        Ok(file)
    }

    #[cfg(windows)]
    fn hash_into(&self, hasher: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.channel.hash(hasher);
        self.record_id.hash(hasher);
        self.window.map(|w| (w.from, w.to)).hash(hasher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_selects_one_record_in_its_channel() {
        let xml = EventViewerTarget::new("System", 1234).view_xml();
        assert!(xml.contains("Path=\"System\""));
        assert!(xml.contains("*[System[(EventRecordID=1234)]]"));
    }

    #[test]
    fn channel_names_are_xml_escaped() {
        let xml = EventViewerTarget::new("A<b>&\"c'", 1).view_xml();
        assert!(xml.contains("Path=\"A&lt;b&gt;&amp;&quot;c&apos;\""));
        assert!(!xml.contains("A<b>"));
    }

    #[test]
    fn the_fallback_view_filters_a_time_window_around_the_event() {
        let xml = EventViewerTarget::new("System", 1)
            .with_time_window(1_765_604_706, 30)
            .view_xml();
        assert!(!xml.contains("EventRecordID"));
        assert!(xml.contains(
            "@SystemTime&gt;='2025-12-13T05:44:36.000Z' and @SystemTime&lt;='2025-12-13T05:45:36.000Z'"
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn other_platforms_report_unsupported() {
        assert_eq!(
            EventViewerTarget::new("System", 1).open(),
            Err(ShellActionError::Unsupported(
                "Event Viewer is Windows only"
            ))
        );
    }
}
