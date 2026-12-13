//! What a reliability record offers outside the app: Event Viewer on the exact event and the
//! dump, report, core or executable file in the file manager. Pure, computed from the stored
//! record; whether a file still exists is decided by the caller.

use std::collections::HashMap;

use uplink_core::DisplayPath;
use uplink_host::shell_actions::EventViewerTarget;
use uplink_proto::installs::ReliabilityEvent;

use super::reliability_lookup::{event_log_name, is_journal_record};

/// Detail keys whose value is a file path and so is shown without the `\\?\` prefix.
pub const PATH_DETAIL_KEYS: [&str; 3] = ["Report path", "Dump path", "Core file"];

/// A path as the user expects to read it; the stored value is never changed.
pub fn display_path(path: &str) -> String {
    DisplayPath::normalise(path).into_owned()
}

/// The event in its log. `EventRecordID` is only unique per channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventViewerAction {
    pub channel: String,
    pub record_id: u64,
    pub provider: String,
    pub event_id: Option<u32>,
}

impl EventViewerAction {
    pub fn target(&self) -> EventViewerTarget {
        EventViewerTarget::new(self.channel.clone(), self.record_id)
    }
}

/// One file the file manager can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAction {
    pub label: &'static str,
    /// Display form, which is also what the reveal validates and the availability map keys on.
    pub path: String,
}

impl FileAction {
    /// Why the button is disabled, or `None` while the file exists (or is not checked yet).
    pub fn disabled_reason(&self, availability: &HashMap<String, bool>) -> Option<&'static str> {
        (availability.get(&self.path) == Some(&false))
            .then_some("The path no longer exists on this computer.")
    }

    pub fn enabled(&self, availability: &HashMap<String, bool>) -> bool {
        self.disabled_reason(availability).is_none() && availability.get(&self.path) == Some(&true)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReliabilityActions {
    /// Absent for journal records: there is no GUI journal viewer across distributions.
    pub event_viewer: Option<EventViewerAction>,
    pub files: Vec<FileAction>,
}

impl ReliabilityActions {
    pub fn for_event(event: &ReliabilityEvent) -> Self {
        let event_viewer = (!is_journal_record(event)).then(|| EventViewerAction {
            channel: event
                .details
                .get("Log")
                .filter(|log| !log.is_empty())
                .cloned()
                .unwrap_or_else(|| event_log_name(event.kind).to_owned()),
            record_id: event.source_record_id,
            provider: event.provider.clone(),
            event_id: event
                .details
                .get("Event ID")
                .and_then(|id| id.trim().parse().ok()),
        });

        let mut files = Vec::new();
        let mut push = |label: &'static str, path: &str| {
            let path = display_path(path.trim());
            if !path.is_empty() && !files.iter().any(|f: &FileAction| f.path == path) {
                files.push(FileAction { label, path });
            }
        };
        for (key, label) in [
            ("Dump path", "Show dump file"),
            ("Report path", "Show report file"),
            ("Core file", "Show core file"),
        ] {
            if let Some(value) = event.details.get(key) {
                value.lines().for_each(|line| push(label, line));
            }
        }
        if let Some(exe) = event.exe_path.as_deref() {
            push("Open directory", exe);
        }
        Self {
            event_viewer,
            files,
        }
    }

    /// Every path whose existence the dialog checks when it opens.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|file| file.path.as_str())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::features::installs::lib::fixtures::reliability;
    use uplink_proto::installs::ReliabilityKind;

    #[test]
    fn display_path_strips_the_verbatim_prefix_only() {
        assert_eq!(display_path(r"\\?\C:\x"), r"C:\x");
        assert_eq!(display_path(r"\\?\UNC\srv\sh\f"), r"\\srv\sh\f");
        assert_eq!(display_path(r"C:\x"), r"C:\x");
        assert_eq!(
            display_path("/var/lib/systemd/coredump/core.1"),
            "/var/lib/systemd/coredump/core.1"
        );
        assert_eq!(display_path(""), "");
    }

    #[test]
    fn a_crash_with_exe_and_report_offers_event_viewer_and_both_files() {
        let mut crash = reliability(0);
        crash.source_record_id = 42;
        crash.exe_path = Some(r"C:\Apps\widget.exe".into());
        crash.details = BTreeMap::from([
            ("Report path".into(), r"\\?\C:\WER\Report.wer".into()),
            ("Event ID".into(), "1000".into()),
            ("Log".into(), "Application".into()),
        ]);
        let actions = ReliabilityActions::for_event(&crash);
        let viewer = actions.event_viewer.clone().expect("event viewer");
        assert_eq!(
            (viewer.channel.as_str(), viewer.record_id, viewer.event_id),
            ("Application", 42, Some(1000))
        );
        let paths: Vec<_> = actions.paths().collect();
        assert_eq!(paths, [r"C:\WER\Report.wer", r"C:\Apps\widget.exe"]);
    }

    #[test]
    fn a_legacy_row_derives_the_channel_and_has_no_event_id() {
        let mut event = reliability(0);
        event.kind = ReliabilityKind::DiskError;
        event.provider = "disk".into();
        let viewer = ReliabilityActions::for_event(&event)
            .event_viewer
            .expect("event viewer");
        assert_eq!((viewer.channel.as_str(), viewer.event_id), ("System", None));
    }

    #[test]
    fn a_journal_record_has_no_event_viewer_and_offers_its_core_file() {
        let mut event = reliability(0);
        event.provider = "systemd-coredump".into();
        event.details.insert(
            "Core file".into(),
            "/var/lib/systemd/coredump/core.1".into(),
        );
        let actions = ReliabilityActions::for_event(&event);
        assert!(actions.event_viewer.is_none());
        assert_eq!(actions.files[0].label, "Show core file");
    }

    #[test]
    fn a_bugcheck_offers_the_dump_and_several_report_lines_one_each() {
        let mut event = reliability(0);
        event.kind = ReliabilityKind::SystemCrash;
        event.exe_path = None;
        event.details = BTreeMap::from([
            ("Dump path".into(), r"C:\Windows\MEMORY.DMP".into()),
            (
                "Report path".into(),
                "C:\\WER\\a.wer\r\n\\\\?\\C:\\WER\\b.dmp\n".into(),
            ),
        ]);
        let files = ReliabilityActions::for_event(&event).files;
        let shown: Vec<_> = files.iter().map(|f| (f.label, f.path.as_str())).collect();
        assert_eq!(
            shown,
            [
                ("Show dump file", r"C:\Windows\MEMORY.DMP"),
                ("Show report file", r"C:\WER\a.wer"),
                ("Show report file", r"C:\WER\b.dmp"),
            ]
        );
    }

    #[test]
    fn availability_decides_whether_a_file_button_is_enabled() {
        let file = FileAction {
            label: "Show dump file",
            path: r"C:\a.dmp".into(),
        };
        let mut known = HashMap::new();
        assert!(!file.enabled(&known));
        assert_eq!(file.disabled_reason(&known), None);
        known.insert(file.path.clone(), true);
        assert!(file.enabled(&known));
        known.insert(file.path.clone(), false);
        assert!(!file.enabled(&known));
        assert!(file.disabled_reason(&known).is_some());
    }

    #[test]
    fn the_normalised_path_passes_the_reveal_validation() {
        use uplink_host::shell_actions::Reveal;
        let shown = display_path(r"\\?\C:\WINDOWS\Minidump\a.dmp");
        if cfg!(windows) {
            assert!(Reveal::validate(&shown).is_ok());
        }
        assert!(Reveal::validate(r"\\?\Volume{1}\a.dmp").is_err());
    }
}
