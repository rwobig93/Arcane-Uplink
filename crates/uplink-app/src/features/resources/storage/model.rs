//! The Storage tab's state without any UI: every volume with its scan slot,
//! and the transitions a scan goes through. Everything here is pure so the
//! lifecycle is tested without a window.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use uplink_osops::scan::{ScanProgress, ScanReport, ScanSource, ScanTree, SizeMode, Totals};
use uplink_osops::volumes::{Volume, VolumeKind, VolumeList, VolumeState};

use super::attribution::Attribution;
use super::fast_scan::{FastScanEligibility, FastScanMode, ScanApproval};
use crate::entity::plan::UacPolicy;
use crate::format::units::format_size;
use crate::platform::elevation::AdminAccess;

pub const NOT_CONNECTED: &str = "Drive no longer connected";
pub const NOT_RESPONDING: &str = "This drive is not responding";
pub const NETWORK_WARNING: &str = "Network drive - scanning can be slow and uses the network";
pub const FAST_SCAN_REMEDY: &str = "Fast scan with administrator approval";
pub const MEASURE_REMEDY: &str = "Measure with administrator rights";
pub const ELEVATED_SCAN_NOTE: &str = "Scanned with administrator rights - results are not saved";
pub const METADATA_NOTE: &str = "\"NTFS metadata\" is the file system's own files. \"Unplaced files\" are entries whose folder could not be determined.";

/// Used space at which the bar turns to a warning, then to danger.
const WARNING_FRACTION: f64 = 0.85;
const DANGER_FRACTION: f64 = 0.95;

/// What the machine says about administrator access and fast scans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanEnv {
    pub windows: bool,
    pub access: AdminAccess,
    pub uac: UacPolicy,
}

impl ScanEnv {
    pub fn current() -> Self {
        Self {
            windows: cfg!(windows),
            access: AdminAccess::current(),
            uac: UacPolicy::read(),
        }
    }

    pub fn eligibility(&self, volume: &Volume) -> FastScanEligibility {
        FastScanEligibility::check_facts(
            self.windows,
            &volume.fs_type,
            volume.kind,
            self.access,
            self.uac,
        )
    }

    /// The checkbox starts on for people who can approve a prompt cheaply.
    pub fn fast_scan_default(&self) -> bool {
        matches!(
            self.access,
            AdminAccess::Administrator | AdminAccess::Elevated
        )
    }
}

/// The sentence under the Fast scan checkbox.
pub fn fast_scan_hint(eligibility: &FastScanEligibility) -> Option<&'static str> {
    match eligibility {
        FastScanEligibility::Eligible {
            mode:
                FastScanMode::Helper {
                    approval: ScanApproval::UacConsent,
                },
        } => Some("Reads the drive's file table directly. Windows asks for approval each time"),
        FastScanEligibility::Eligible {
            mode:
                FastScanMode::Helper {
                    approval: ScanApproval::UacCredentials,
                },
        } => Some(
            "Reads the drive's file table directly. Windows asks for an administrator's password each time",
        ),
        _ => None,
    }
}

/// A finished scan the tab shows.
#[derive(Debug, Clone)]
pub struct ReadyScan {
    pub tree: Arc<ScanTree>,
    /// Joined after the scan; `None` until the join finishes.
    pub attribution: Option<Arc<Attribution>>,
    pub scanned_at_ms: u64,
    pub report: ScanReport,
    /// Why the result was not saved, when it was not.
    pub save_note: Option<String>,
    /// Counted once per tree so drawing a frame never walks it.
    pub totals: Totals,
    pub unreadable: usize,
}

impl ReadyScan {
    pub fn new(tree: Arc<ScanTree>, report: ScanReport, scanned_at_ms: u64) -> Self {
        let mut ready = Self {
            tree,
            attribution: None,
            scanned_at_ms,
            report,
            save_note: None,
            totals: Totals::default(),
            unreadable: 0,
        };
        ready.refresh_summary();
        ready
    }

    /// Recounts after the tree changed.
    pub fn refresh_summary(&mut self) {
        self.totals = self.tree.totals();
        self.unreadable = self.tree.unreadable_count();
    }
}

#[derive(Debug, Clone, Default)]
pub enum ScanSlot {
    #[default]
    Idle,
    /// The saved scan is being read.
    Loading,
    /// The administrator prompt of a fast scan is on screen.
    AwaitingApproval,
    Scanning {
        source: ScanSource,
        progress: Option<ScanProgress>,
        started: Instant,
        /// Why the fast scan was abandoned for this walker scan.
        fallback: Option<String>,
    },
    Ready(Box<ReadyScan>),
    Cancelled,
    Failed {
        reason: String,
    },
}

impl ScanSlot {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::AwaitingApproval | Self::Scanning { .. })
    }
}

#[derive(Debug, Clone)]
pub struct VolumeView {
    pub volume: Volume,
    pub slot: ScanSlot,
    /// The previous result, restored if a rescan is cancelled.
    kept: Option<Box<ReadyScan>>,
    /// The drive is in the latest listing.
    pub present: bool,
    pub eligibility: FastScanEligibility,
}

impl VolumeView {
    pub fn key(&self) -> &str {
        &self.volume.id.0
    }

    pub fn used(&self) -> u64 {
        self.volume
            .total_bytes
            .saturating_sub(self.volume.free_bytes)
    }

    pub fn used_fraction(&self) -> f32 {
        if self.volume.total_bytes == 0 {
            return 0.0;
        }
        (self.used() as f64 / self.volume.total_bytes as f64) as f32
    }

    pub fn bar_tone(&self) -> crate::kit::chart::Tone {
        use crate::kit::chart::Tone;
        let fraction = self.used_fraction();
        if fraction >= DANGER_FRACTION as f32 {
            Tone::Danger
        } else if fraction >= WARNING_FRACTION as f32 {
            Tone::Warning
        } else {
            Tone::Accent
        }
    }

    pub fn eligibility_offers_fast(&self) -> bool {
        matches!(self.eligibility, FastScanEligibility::Eligible { .. })
    }

    pub fn is_network(&self) -> bool {
        self.volume.kind == VolumeKind::Network
    }

    /// The name shown on the row: the label, else the primary path.
    pub fn title(&self) -> String {
        match (&self.volume.label, self.volume.primary_path()) {
            (Some(label), Some(path)) if !label.is_empty() => format!("{label} ({path})"),
            (_, Some(path)) => path.to_string(),
            (Some(label), None) if !label.is_empty() => label.clone(),
            _ => self.volume.id.0.clone(),
        }
    }

    /// The primary mount path, with "+N more" for further mounts.
    pub fn mount_summary(&self) -> String {
        let primary = self.volume.primary_path().unwrap_or_default();
        match self.volume.mount_paths.len() {
            0 | 1 => primary.to_string(),
            more => format!("{primary} +{} more", more - 1),
        }
    }

    pub fn ready(&self) -> Option<&ReadyScan> {
        match &self.slot {
            ScanSlot::Ready(ready) => Some(ready),
            _ => None,
        }
    }

    /// Space the volume uses that the scan did not find; `None` where the
    /// figure means nothing (network drives count other users' quotas).
    pub fn unaccounted(&self, scanned_alloc: u64) -> Option<u64> {
        if self.is_network() {
            return None;
        }
        Some(self.used().saturating_sub(scanned_alloc))
    }

    /// "Not scanned", "Scanned 3h ago", "Scanning 42%".
    pub fn scan_label(&self, now_ms: u64) -> String {
        match &self.slot {
            ScanSlot::AwaitingApproval => "Waiting for Windows approval".into(),
            ScanSlot::Scanning { progress, .. } => match self.percent(progress.as_ref()) {
                Some(percent) => format!("Scanning {percent}%"),
                None => "Scanning".into(),
            },
            ScanSlot::Ready(ready) => format!(
                "Scanned {}",
                crate::kit::last_updated::format_relative_age(ready.scanned_at_ms, now_ms)
            ),
            ScanSlot::Loading => "Reading saved scan".into(),
            ScanSlot::Cancelled => "Scan cancelled".into(),
            ScanSlot::Failed { .. } => "Scan failed".into(),
            ScanSlot::Idle => "Not scanned".into(),
        }
    }

    /// Progress as a whole percent, never 100 before the scan is done: the
    /// file table reports records read, the walker compares bytes found with
    /// the space the volume uses.
    pub fn percent(&self, progress: Option<&ScanProgress>) -> Option<u32> {
        let progress = progress?;
        let fraction = match progress.records {
            Some((_, 0)) => return None,
            Some((read, total)) => read as f64 / total as f64,
            None => {
                let used = self.used();
                if used == 0 {
                    return None;
                }
                progress.bytes_alloc as f64 / used as f64
            }
        };
        Some((fraction * 100.0).clamp(0.0, 99.0) as u32)
    }
}

/// How a scan is run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanPlan {
    Fast(FastScanEligibility),
    Walker,
}

/// What asking for a scan leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanDecision {
    Start(ScanPlan),
    /// Network drives need a confirmation before the first scan.
    ConfirmNetwork,
    /// Another scan (the id) runs; the user decides whether to stop it.
    AskStopRunning(String),
    /// The volume cannot be scanned right now, with the reason.
    Unavailable(String),
    Unknown,
}

/// Which remedy an unreadable-folder banner offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remedy {
    /// Rescan with the fast scan (one administrator approval).
    FastScan,
    /// Measure each unreadable folder with administrator rights.
    MeasureFolders,
}

impl Remedy {
    pub fn label(self) -> &'static str {
        match self {
            Self::FastScan => FAST_SCAN_REMEDY,
            Self::MeasureFolders => MEASURE_REMEDY,
        }
    }

    pub fn for_scan(
        env: &ScanEnv,
        eligibility: &FastScanEligibility,
        report: &ScanReport,
    ) -> Option<Self> {
        if report.elevated || env.access == AdminAccess::Elevated {
            return None;
        }
        if !env.windows {
            return Some(Self::MeasureFolders);
        }
        Some(match eligibility {
            FastScanEligibility::Eligible { .. } => Self::FastScan,
            FastScanEligibility::NotEligible { .. } => Self::MeasureFolders,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerTone {
    Info,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub tone: BannerTone,
    pub text: String,
    pub remedy: Option<Remedy>,
}

/// The sentences under a finished scan.
pub fn banners(view: &VolumeView, ready: &ReadyScan, env: &ScanEnv) -> Vec<Banner> {
    let report = &ready.report;
    let mut banners = Vec::new();
    let mut push = |tone, text: String, remedy| {
        banners.push(Banner { tone, text, remedy });
    };
    if !view.present {
        push(BannerTone::Warning, NOT_CONNECTED.into(), None);
    }
    if let Some(reason) = &report.fallback_reason {
        push(BannerTone::Info, fallback_note(reason), None);
    }
    if report.elevated {
        push(BannerTone::Info, ELEVATED_SCAN_NOTE.into(), None);
    } else if let Some(note) = &ready.save_note {
        push(BannerTone::Info, note.clone(), None);
    }
    if ready.unreadable > 0 {
        let mut text = match view.unaccounted(ready.totals.alloc) {
            Some(bytes) => format!(
                "Some folders could not be read ({} not accounted for)",
                format_size(Some(bytes))
            ),
            None => "Some folders could not be read (the space they use is unknown)".into(),
        };
        if let Some(streams) = report.alternate_stream_bytes.filter(|bytes| *bytes > 0) {
            text.push_str(&format!(
                ". Alternate data streams: {}",
                format_size(Some(streams))
            ));
        }
        push(
            BannerTone::Warning,
            text,
            Remedy::for_scan(env, &view.eligibility, report),
        );
    }
    if report.source == ScanSource::NtfsMft {
        push(BannerTone::Info, METADATA_NOTE.into(), None);
    }
    banners
}

/// "Fast scan was not used: <reason>"; reasons from the fast scan already say
/// the drive was scanned normally.
pub fn fallback_note(reason: &str) -> String {
    let reason = reason.trim_end_matches('.');
    if reason.ends_with("Scanned normally") {
        format!("Fast scan was not used: {reason}")
    } else {
        format!("Fast scan was not used: {reason}. Scanned normally")
    }
}

/// What the tab holds: the volumes, the one open, and the settings.
#[derive(Debug, Clone)]
pub struct StorageModel {
    pub volumes: Vec<VolumeView>,
    pub hidden_volumes: u32,
    pub selected: Option<String>,
    pub size_mode: SizeMode,
    pub fast_scan: bool,
    pub env: ScanEnv,
    /// Network drives the user confirmed scanning this session.
    confirmed_networks: HashSet<String>,
    /// The volumes list arrived at least once.
    pub listed: bool,
    /// Why no volumes could be listed.
    pub list_error: Option<String>,
}

impl StorageModel {
    pub fn new(
        env: ScanEnv,
        size_mode: SizeMode,
        fast_scan: bool,
        selected: Option<String>,
    ) -> Self {
        Self {
            volumes: Vec::new(),
            hidden_volumes: 0,
            selected,
            size_mode,
            fast_scan,
            env,
            confirmed_networks: HashSet::new(),
            listed: false,
            list_error: None,
        }
    }

    pub fn get(&self, id: &str) -> Option<&VolumeView> {
        self.volumes.iter().find(|view| view.key() == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut VolumeView> {
        self.volumes.iter_mut().find(|view| view.key() == id)
    }

    pub fn selected_view(&self) -> Option<&VolumeView> {
        self.selected.as_deref().and_then(|id| self.get(id))
    }

    /// The finished scan of a volume, for editing after an action.
    pub fn ready_mut(&mut self, id: &str) -> Option<&mut ReadyScan> {
        match &mut self.get_mut(id)?.slot {
            ScanSlot::Ready(ready) => Some(ready),
            _ => None,
        }
    }

    /// Makes the selected volume's tree sort by the active size mode. Returns the new tree when it
    /// had to change (its roll-ups no longer match and must be joined again).
    pub fn sync_selected_tree_mode(&mut self) -> Option<Arc<ScanTree>> {
        let mode = self.size_mode;
        let id = self.selected.clone()?;
        let ready = self.ready_mut(&id)?;
        if ready.tree.size_mode() == mode {
            return None;
        }
        Arc::make_mut(&mut ready.tree).set_size_mode(mode);
        ready.attribution = None;
        Some(ready.tree.clone())
    }

    /// Replaces the tree after an in-place change and drops the roll-ups that no longer match it.
    pub fn tree_edited(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut ScanTree),
    ) -> Option<Arc<ScanTree>> {
        let ready = self.ready_mut(id)?;
        edit(Arc::make_mut(&mut ready.tree));
        ready.attribution = None;
        ready.refresh_summary();
        Some(ready.tree.clone())
    }

    /// Stores a rescanned tree for the volume.
    pub fn tree_replaced(&mut self, id: &str, tree: Arc<ScanTree>) -> bool {
        let Some(ready) = self.ready_mut(id) else {
            return false;
        };
        ready.tree = tree;
        ready.attribution = None;
        ready.refresh_summary();
        true
    }

    /// The volume with a scan running or waiting for approval.
    pub fn running(&self) -> Option<&VolumeView> {
        self.volumes.iter().find(|view| view.slot.is_busy())
    }

    pub fn is_busy(&self) -> bool {
        self.running().is_some()
    }

    /// Merges a fresh listing. A volume that left keeps its result (and a
    /// running scan) as "no longer connected"; the ids of volumes seen for
    /// the first time are returned so their saved scans can be read.
    pub fn set_volumes(&mut self, list: VolumeList) -> Vec<String> {
        let mut added = Vec::new();
        for view in &mut self.volumes {
            view.present = false;
        }
        for volume in list.volumes {
            let eligibility = self.env.eligibility(&volume);
            match self.get_mut(&volume.id.0) {
                Some(view) => {
                    view.volume = volume;
                    view.present = true;
                    view.eligibility = eligibility;
                }
                None => {
                    added.push(volume.id.0.clone());
                    self.volumes.push(VolumeView {
                        volume,
                        slot: ScanSlot::Loading,
                        kept: None,
                        present: true,
                        eligibility,
                    });
                }
            }
        }
        self.volumes
            .retain(|view| view.present || view.slot.is_busy() || view.ready().is_some());
        self.hidden_volumes = list.hidden_volumes;
        self.listed = true;
        self.list_error = None;
        let selected_exists = self
            .selected
            .as_deref()
            .is_some_and(|id| self.get(id).is_some());
        if !selected_exists {
            self.selected = self.volumes.first().map(|view| view.key().to_string());
        }
        added
    }

    pub fn list_failed(&mut self, reason: String) {
        self.listed = true;
        self.list_error = Some(reason);
    }

    /// Decides what a Scan press does, without changing anything.
    pub fn request_scan(&self, id: &str) -> ScanDecision {
        let Some(view) = self.get(id) else {
            return ScanDecision::Unknown;
        };
        if !view.present {
            return ScanDecision::Unavailable(NOT_CONNECTED.into());
        }
        match &view.volume.state {
            VolumeState::Ready => {}
            VolumeState::NotResponding => return ScanDecision::Unavailable(NOT_RESPONDING.into()),
            VolumeState::Unavailable { reason } => {
                return ScanDecision::Unavailable(reason.clone())
            }
        }
        if let Some(running) = self.running() {
            return ScanDecision::AskStopRunning(running.key().to_string());
        }
        if view.is_network() && !self.confirmed_networks.contains(id) {
            return ScanDecision::ConfirmNetwork;
        }
        let plan = match (&view.eligibility, self.fast_scan) {
            (FastScanEligibility::Eligible { .. }, true) => {
                ScanPlan::Fast(view.eligibility.clone())
            }
            _ => ScanPlan::Walker,
        };
        ScanDecision::Start(plan)
    }

    pub fn confirm_network(&mut self, id: &str) {
        self.confirmed_networks.insert(id.to_string());
    }

    /// Marks the scan as started. A helper fast scan waits for the prompt.
    pub fn begin(&mut self, id: &str, plan: &ScanPlan, now: Instant) {
        let Some(view) = self.get_mut(id) else { return };
        if let ScanSlot::Ready(ready) = std::mem::take(&mut view.slot) {
            view.kept = Some(ready);
        }
        view.slot = match plan {
            ScanPlan::Fast(FastScanEligibility::Eligible {
                mode: FastScanMode::Helper { .. },
            }) => ScanSlot::AwaitingApproval,
            ScanPlan::Fast(_) => ScanSlot::Scanning {
                source: ScanSource::NtfsMft,
                progress: None,
                started: now,
                fallback: None,
            },
            ScanPlan::Walker => ScanSlot::Scanning {
                source: ScanSource::Walker,
                progress: None,
                started: now,
                fallback: None,
            },
        };
    }

    /// A progress update; the first one after the prompt starts the scan.
    pub fn progress(&mut self, id: &str, update: ScanProgress, now: Instant) {
        let Some(view) = self.get_mut(id) else { return };
        match &mut view.slot {
            ScanSlot::AwaitingApproval => {
                view.slot = ScanSlot::Scanning {
                    source: ScanSource::NtfsMft,
                    progress: Some(update),
                    started: now,
                    fallback: None,
                };
            }
            ScanSlot::Scanning { progress, .. } => *progress = Some(update),
            _ => {}
        }
    }

    /// The fast scan ended without a tree; the caller starts the walker.
    /// `false` when the volume was not running a fast scan.
    pub fn fall_back(&mut self, id: &str, message: String, now: Instant) -> bool {
        let Some(view) = self.get_mut(id) else {
            return false;
        };
        let fast = match &view.slot {
            ScanSlot::AwaitingApproval => true,
            ScanSlot::Scanning { source, .. } => *source == ScanSource::NtfsMft,
            _ => false,
        };
        if fast {
            view.slot = ScanSlot::Scanning {
                source: ScanSource::Walker,
                progress: None,
                started: now,
                fallback: Some(message),
            };
        }
        fast
    }

    /// Stores a finished scan and says whether it may be saved.
    pub fn finished(
        &mut self,
        id: &str,
        tree: Arc<ScanTree>,
        mut report: ScanReport,
        scanned_at_ms: u64,
    ) -> bool {
        let Some(view) = self.get_mut(id) else {
            return false;
        };
        if let ScanSlot::Scanning {
            fallback: Some(reason),
            ..
        } = &view.slot
        {
            report.fallback_reason = Some(reason.clone());
        }
        let save = !report.elevated;
        view.kept = None;
        view.slot = ScanSlot::Ready(Box::new(ReadyScan::new(tree, report, scanned_at_ms)));
        save
    }

    /// The scan was stopped; the earlier result comes back if there was one.
    pub fn cancelled(&mut self, id: &str) {
        let Some(view) = self.get_mut(id) else { return };
        view.slot = match view.kept.take() {
            Some(ready) => ScanSlot::Ready(ready),
            None => ScanSlot::Cancelled,
        };
    }

    pub fn failed(&mut self, id: &str, reason: String) {
        if let Some(view) = self.get_mut(id) {
            view.kept = None;
            view.slot = ScanSlot::Failed { reason };
        }
    }

    /// A saved scan was read.
    pub fn cache_loaded(
        &mut self,
        id: &str,
        tree: Arc<ScanTree>,
        report: ScanReport,
        scanned_at_ms: u64,
    ) {
        if let Some(view) = self.get_mut(id) {
            if matches!(view.slot, ScanSlot::Loading) {
                view.slot = ScanSlot::Ready(Box::new(ReadyScan::new(tree, report, scanned_at_ms)));
            }
        }
    }

    /// No saved scan could be used.
    pub fn cache_empty(&mut self, id: &str) {
        if let Some(view) = self.get_mut(id) {
            if matches!(view.slot, ScanSlot::Loading) {
                view.slot = ScanSlot::Idle;
            }
        }
    }

    /// Attaches the join when it still belongs to the volume's tree.
    pub fn attributed(
        &mut self,
        id: &str,
        tree: &Arc<ScanTree>,
        attribution: Arc<Attribution>,
    ) -> bool {
        if let Some(view) = self.get_mut(id) {
            if let ScanSlot::Ready(ready) = &mut view.slot {
                if Arc::ptr_eq(&ready.tree, tree) {
                    ready.attribution = Some(attribution);
                    return true;
                }
            }
        }
        false
    }

    pub fn save_note(&mut self, id: &str, tree: &Arc<ScanTree>, note: String) {
        if let Some(view) = self.get_mut(id) {
            if let ScanSlot::Ready(ready) = &mut view.slot {
                if Arc::ptr_eq(&ready.tree, tree) {
                    ready.save_note = Some(note);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
