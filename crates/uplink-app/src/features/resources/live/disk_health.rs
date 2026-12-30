//! Disk health per volume on the Overview tab, or why the service cannot read it.

use iced::widget::{column, row, text};
use iced::{Alignment, Element};
use uplink_proto::resources::{
    ResourceSnapshot, SmartDetail, SmartHealth, SmartProblem, SmartUnknownReason,
};

use crate::features::settings::disk_health_problem_text;
use crate::kit::badge::{Badge, Tone};
use crate::kit::focus_button::focus_button;
use crate::kit::key_stop::{KeyResponse, KeyStop};
use crate::kit::panel::Panel;
use crate::theme::{ButtonKind, Palette};

#[derive(Debug, PartialEq, Eq)]
struct Volume {
    name: String,
    state: &'static str,
    tone: Tone,
    reason: String,
}

/// One entry per volume with a result; a service without details for its values gets none.
fn volumes(snapshot: &ResourceSnapshot) -> Vec<Volume> {
    let mut seen = Vec::new();
    snapshot
        .disks
        .iter()
        .filter_map(|disk| {
            let health = disk.smart?;
            let detail = snapshot.capabilities.smart_details.get(&disk.name)?;
            // One device can be mounted several times, as btrfs subvolumes are.
            if seen.contains(&&disk.name) {
                return None;
            }
            seen.push(&disk.name);
            let (state, tone) = match health {
                SmartHealth::Passed => ("Passed", Tone::Success),
                SmartHealth::Failing => ("Failing", Tone::Warning),
                SmartHealth::Unknown => ("Unknown", Tone::Neutral),
            };
            Some(Volume {
                name: disk.mount_point.as_ref().unwrap_or(&disk.name).clone(),
                state,
                tone,
                reason: reason(health, detail),
            })
        })
        .collect()
}

fn reason(health: SmartHealth, detail: &SmartDetail) -> String {
    let disk = detail.disk.as_deref().unwrap_or("behind this volume");
    match health {
        SmartHealth::Passed => format!("Disk {disk} reports no problem"),
        SmartHealth::Failing => {
            format!("Disk {disk} reports that it is failing. Back up your data.")
        }
        SmartHealth::Unknown => {
            unknown_text(detail.unknown.unwrap_or(SmartUnknownReason::Unsupported)).to_owned()
        }
    }
}

const fn unknown_text(reason: SmartUnknownReason) -> &'static str {
    match reason {
        SmartUnknownReason::NotChecked => "Not checked yet",
        SmartUnknownReason::Asleep => "The disk is asleep and was not woken",
        SmartUnknownReason::OpenFailed => "The disk could not be opened",
        SmartUnknownReason::NoAnswer => "The disk did not answer the check",
        SmartUnknownReason::NoDisk => "No disk was found behind this volume",
        SmartUnknownReason::VirtualDisk => "Virtual disks have no health data",
        SmartUnknownReason::UsbBridge => "Disks connected by USB are not checked",
        SmartUnknownReason::RaidController => "Disks behind a RAID controller are not checked",
        SmartUnknownReason::Unsupported => "This disk does not report its health",
    }
}

/// The problem to show, which there is only while disk health is on.
pub fn problem(snapshot: &ResourceSnapshot, on: bool) -> Option<SmartProblem> {
    snapshot.capabilities.smart_problem.filter(|_| on)
}

/// `None` while there is nothing to show, which includes disk health being off.
pub fn view<'a, M: Clone + 'a>(
    snapshot: &ResourceSnapshot,
    problem: Option<SmartProblem>,
    open_settings: M,
    p: Palette,
) -> Option<Element<'a, M>> {
    let panel = |body| Panel::new(body).title("Disk health").view(p);
    if let Some(problem) = problem {
        let open = focus_button(p, text("Open Settings > Data storage").size(13))
            .padding([6, 14])
            .style(p.button(ButtonKind::Ghost))
            .on_press(open_settings);
        let line = text(disk_health_problem_text(problem))
            .size(12)
            .color(p.warning);
        return Some(panel(column![line, open].spacing(8)));
    }
    let volumes = volumes(snapshot);
    if volumes.is_empty() {
        return None;
    }
    let rows = volumes.into_iter().map(|volume| {
        let color = match volume.tone {
            Tone::Warning => p.warning,
            _ => p.text_secondary,
        };
        let line = row![
            Badge::new(volume.state)
                .tone(volume.tone)
                .view_fixed(p, 72.0),
            text(volume.name).size(13).color(p.text),
            text(volume.reason).size(12).color(color),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .wrap();
        // Nothing to press; the key handler only makes the row a tab stop.
        KeyStop::new(p, line)
            .on_key(|_| KeyResponse::Ignored)
            .into()
    });
    Some(panel(column(rows).spacing(8)))
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::DiskStats;

    use super::*;
    use crate::features::resources::live::metrics::tests::{disk, snapshot};

    fn with(health: Option<SmartHealth>, detail: Option<SmartDetail>) -> ResourceSnapshot {
        let mut s = snapshot();
        s.disks = vec![DiskStats {
            smart: health,
            ..disk("/dev/sda1", "/", true)
        }];
        s.capabilities
            .smart_details
            .extend(detail.map(|d| ("/dev/sda1".to_owned(), d)));
        s
    }

    fn detail(unknown: Option<SmartUnknownReason>) -> Option<SmartDetail> {
        Some(SmartDetail {
            disk: Some("sda".into()),
            unknown,
        })
    }

    #[test]
    fn nothing_is_shown_while_off_or_without_details() {
        assert!(volumes(&with(None, None)).is_empty());
        assert!(volumes(&with(Some(SmartHealth::Unknown), None)).is_empty());
        assert!(view(&with(None, None), None, (), Palette::default()).is_none());
    }

    #[test]
    fn a_problem_keeps_the_panel_only_while_disk_health_is_on() {
        let mut s = with(None, None);
        s.capabilities.smart_problem = Some(SmartProblem::ToolMissing);
        assert_eq!(problem(&s, false), None);
        let shown = problem(&s, true);
        assert_eq!(shown, Some(SmartProblem::ToolMissing));
        assert!(view(&s, shown, (), Palette::default()).is_some());
    }

    #[test]
    fn a_failing_disk_is_a_warning_in_words() {
        let shown = volumes(&with(Some(SmartHealth::Failing), detail(None)));
        assert_eq!(shown[0].tone, Tone::Warning);
        assert_eq!(shown[0].state, "Failing");
        assert_eq!(
            shown[0].reason,
            "Disk sda reports that it is failing. Back up your data."
        );
        let passed = volumes(&with(Some(SmartHealth::Passed), detail(None)));
        assert_eq!(passed[0].reason, "Disk sda reports no problem");
    }

    #[test]
    fn each_unknown_reason_has_a_calm_text() {
        use SmartUnknownReason as R;
        let mut texts = Vec::new();
        for why in [
            R::NotChecked,
            R::Asleep,
            R::OpenFailed,
            R::NoAnswer,
            R::NoDisk,
            R::VirtualDisk,
            R::UsbBridge,
            R::RaidController,
            R::Unsupported,
        ] {
            let shown = volumes(&with(Some(SmartHealth::Unknown), detail(Some(why))));
            assert_eq!(shown[0].tone, Tone::Neutral);
            assert!(!shown[0].reason.is_empty() && !texts.contains(&shown[0].reason));
            texts.push(shown[0].reason.clone());
        }
    }

    #[test]
    fn a_device_mounted_twice_is_listed_once() {
        let mut s = with(Some(SmartHealth::Passed), detail(None));
        let again = DiskStats {
            mount_point: Some("/home".into()),
            ..s.disks[0].clone()
        };
        s.disks.push(again);
        assert_eq!(volumes(&s).len(), 1);
    }
}
