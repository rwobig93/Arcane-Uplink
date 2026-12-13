//! Space held by files that were deleted while a program still has them open (Linux).
//!
//! The grouping and the per-row choices are plain data so they can be tested on any host; only
//! reading `/proc` and the panel itself are Linux-only.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashSet;

use uplink_osops::volumes::Volume;
use uplink_proto::actions::{DeletedOpenFile, ProcessTarget};

use crate::entity::ActionPlan;
use uplink_core::entity_policy::Verdict;

pub const EMPTY: &str = "No deleted files are holding space";
pub const PARTIAL: &str = "Only your own programs were checked";

/// What can be done about the program holding a deleted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolderAction {
    /// Restarting the unit frees the space and brings the service back.
    RestartService {
        unit: String,
    },
    EndProgram,
    /// Neither is offered; the reason says why.
    Blocked {
        reason: String,
    },
}

impl HolderAction {
    /// `unit` is the service unit that owns the holder, when there is one; `plan` is the end
    /// program decision for that holder.
    pub fn choose(unit: Option<String>, plan: &ActionPlan) -> Self {
        match (&plan.verdict, unit) {
            (Verdict::Denied { reason }, _) => Self::Blocked {
                reason: reason.clone(),
            },
            (_, Some(unit)) => Self::RestartService { unit },
            _ => Self::EndProgram,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldRow {
    pub path: String,
    pub bytes: u64,
    pub holder: ProcessTarget,
    pub action: HolderAction,
}

/// The deleted files held on one volume.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VolumeHeld {
    pub volume: String,
    /// Each deleted file once, however many programs hold it.
    pub bytes: u64,
    pub rows: Vec<HeldRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Held {
    pub volumes: Vec<VolumeHeld>,
    /// Files whose volume could not be told.
    pub unplaced: VolumeHeld,
}

impl Held {
    /// Groups `files` by the volume whose mount path is the longest prefix of the file's path.
    /// Rows are largest first; a file held by several programs adds its bytes once.
    pub fn build(
        files: &[DeletedOpenFile],
        volumes: &[Volume],
        unit_of: impl Fn(u32) -> Option<String>,
        plan: impl Fn(&ProcessTarget) -> ActionPlan,
    ) -> Self {
        let mut held = Self::default();
        let mut counted: HashSet<(&str, u64)> = HashSet::new();
        for file in files {
            let group = match owner(&file.path, volumes) {
                Some(id) => {
                    let index = match held.volumes.iter().position(|group| group.volume == id) {
                        Some(index) => index,
                        None => {
                            held.volumes.push(VolumeHeld {
                                volume: id.to_owned(),
                                ..VolumeHeld::default()
                            });
                            held.volumes.len() - 1
                        }
                    };
                    &mut held.volumes[index]
                }
                None => &mut held.unplaced,
            };
            if counted.insert((file.path.as_str(), file.bytes)) {
                group.bytes += file.bytes;
            }
            group.rows.push(HeldRow {
                path: file.path.clone(),
                bytes: file.bytes,
                holder: file.holder.clone(),
                action: HolderAction::choose(unit_of(file.holder.pid), &plan(&file.holder)),
            });
        }
        for group in held.volumes.iter_mut().chain([&mut held.unplaced]) {
            group
                .rows
                .sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
        }
        held.volumes
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.volume.cmp(&b.volume)));
        held
    }

    pub fn for_volume(&self, id: &str) -> Option<&VolumeHeld> {
        self.volumes.iter().find(|group| group.volume == id)
    }

    pub fn total(&self) -> u64 {
        self.volumes.iter().map(|group| group.bytes).sum::<u64>() + self.unplaced.bytes
    }
}

/// The volume with the longest mount path that contains `path`; the path may end with the
/// " (deleted)" marker the kernel appends.
fn owner<'a>(path: &str, volumes: &'a [Volume]) -> Option<&'a str> {
    let path = path.strip_suffix(" (deleted)").unwrap_or(path);
    volumes
        .iter()
        .flat_map(|volume| {
            volume
                .mount_paths
                .iter()
                .map(move |mount| (volume.id.0.as_str(), mount.as_str()))
        })
        .filter(|(_, mount)| contains(mount, path))
        .max_by_key(|(_, mount)| mount.len())
        .map(|(id, _)| id)
}

fn contains(mount: &str, path: &str) -> bool {
    let mount = mount.trim_end_matches('/');
    mount.is_empty()
        || path == mount
        || path
            .strip_prefix(mount)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Where the panel stands.
#[derive(Debug, Clone, Default)]
pub enum Load {
    #[default]
    Idle,
    Loading,
    Loaded {
        held: Held,
        /// Everyone's programs were included.
        everyone: bool,
        checked_ms: u64,
    },
    Failed(String),
}

#[cfg(target_os = "linux")]
pub use self::linux::{fetch_everyone, fetch_own, panel, Message, Request};

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    use iced::widget::{column, row, space, text};
    use iced::{Alignment, Element, Length};
    use uplink_osops::holders::DeletedOpenScan;
    use uplink_osops::process::unit_of;
    use uplink_proto::actions::{ActCommand, ActRequest, DeletedOpenFile, JobResult, JobState};

    use super::{HeldRow, HolderAction, Load, EMPTY, PARTIAL};
    use crate::entity::agent::{ActionsApi, ActionsClient};
    use crate::format::units::format_size;
    use crate::kit::form::small_button;
    use crate::kit::panel::Panel;
    use crate::theme::{ButtonKind, Palette};
    use uplink_host::ipc::HostHandle;

    #[derive(Debug, Clone)]
    pub enum Message {
        Check,
        Everyone,
        Act(HeldRow),
    }

    /// What a finished read returns: the files and the unit of every holder.
    #[derive(Debug, Clone)]
    pub struct Request {
        pub files: Vec<DeletedOpenFile>,
        pub units: HashMap<u32, String>,
    }

    fn units_of(files: &[DeletedOpenFile]) -> HashMap<u32, String> {
        files
            .iter()
            .filter_map(|file| unit_of(file.holder.pid).map(|unit| (file.holder.pid, unit)))
            .collect()
    }

    /// The caller's own programs only. Blocking.
    pub fn fetch_own() -> Result<Request, String> {
        let cancel = AtomicBool::new(false);
        let found = DeletedOpenScan::run(&cancel).map_err(|error| error.to_string())?;
        let files: Vec<DeletedOpenFile> = found
            .into_iter()
            .flat_map(|open| {
                let (path, bytes) = (open.path, open.bytes);
                open.holders.into_iter().map(move |holder| DeletedOpenFile {
                    path: path.clone(),
                    bytes,
                    holder: uplink_proto::actions::ProcessTarget {
                        pid: holder.pid,
                        start: match holder.start {
                            uplink_osops::start_time::StartTime::EpochSeconds(s) => {
                                uplink_proto::actions::ProcessStart::EpochSeconds(s)
                            }
                            uplink_osops::start_time::StartTime::NativeTicks(t) => {
                                uplink_proto::actions::ProcessStart::NativeTicks(t)
                            }
                        },
                        name: holder.name,
                        exe_path: None,
                    },
                    fd: holder.fd,
                })
            })
            .collect();
        let units = units_of(&files);
        Ok(Request { files, units })
    }

    /// Everyone's programs, through the agent (and its approval).
    pub async fn fetch_everyone(host: Arc<HostHandle>) -> Result<Request, String> {
        let client = ActionsClient::new(host);
        let mut view = client
            .act(ActRequest::direct(ActCommand::ListDeletedOpenFiles))
            .await
            .map_err(|failure| failure.message())?;
        let files = loop {
            match view.state {
                JobState::Succeeded(JobResult::DeletedOpenFiles(files)) => break files,
                JobState::Running => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    view = client
                        .job(view.id.clone())
                        .await
                        .map_err(|failure| failure.message())?;
                }
                JobState::Failed(failure) => return Err(failure.message),
                _ => return Err("The list was not produced".to_owned()),
            }
        };
        let units = tokio::task::spawn_blocking({
            let files = files.clone();
            move || units_of(&files)
        })
        .await
        .unwrap_or_default();
        Ok(Request { files, units })
    }

    /// The panel body for the open volume.
    pub fn panel<'a>(load: &'a Load, volume: &str, busy: bool, p: Palette) -> Element<'a, Message> {
        let check = |label: &str, message: Message| {
            small_button(
                p,
                label.to_owned(),
                ButtonKind::Ghost,
                (!busy).then_some(message),
            )
        };
        let body: Element<Message> = match load {
            Load::Idle => check("Check for deleted files still in use", Message::Check),
            Load::Loading => text("Checking...").size(12).color(p.text_muted).into(),
            Load::Failed(reason) => column![
                text(reason.clone()).size(12).color(p.warning),
                check("Try again", Message::Check)
            ]
            .spacing(6)
            .into(),
            Load::Loaded { held, everyone, .. } => {
                let mut body = column![].spacing(6);
                match held
                    .for_volume(volume)
                    .filter(|group| !group.rows.is_empty())
                {
                    None => body = body.push(text(EMPTY).size(12).color(p.text_muted)),
                    Some(group) => {
                        body = body.push(
                            text(format!(
                                "{} held by programs that still have deleted files open",
                                format_size(Some(group.bytes))
                            ))
                            .size(12)
                            .color(p.text_secondary),
                        );
                        for held in &group.rows {
                            body = body.push(row_view(held, busy, p));
                        }
                    }
                }
                let mut footer = row![check("Check again", Message::Check)].spacing(8);
                if !everyone {
                    footer = footer
                        .push(text(PARTIAL).size(12).color(p.text_muted))
                        .push(check("Include other users' programs", Message::Everyone));
                }
                body.push(footer.align_y(Alignment::Center)).into()
            }
        };
        Panel::new(body)
            .title("Deleted files still in use")
            .padding(10)
            .view(p)
    }

    fn row_view<'a>(held: &'a HeldRow, busy: bool, p: Palette) -> Element<'a, Message> {
        let action: Element<Message> = match &held.action {
            HolderAction::RestartService { unit } => small_button(
                p,
                format!("Restart {unit}"),
                ButtonKind::Ghost,
                (!busy).then(|| Message::Act(held.clone())),
            ),
            HolderAction::EndProgram => small_button(
                p,
                "End program",
                ButtonKind::Ghost,
                (!busy).then(|| Message::Act(held.clone())),
            ),
            HolderAction::Blocked { reason } => {
                text(reason.clone()).size(12).color(p.text_muted).into()
            }
        };
        row![
            text(held.path.clone())
                .size(12)
                .width(Length::FillPortion(4)),
            text(format_size(Some(held.bytes)))
                .size(12)
                .width(Length::FillPortion(1)),
            text(held.holder.name.clone())
                .size(12)
                .width(Length::FillPortion(2)),
            space().width(Length::Fixed(6.0)),
            action,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::actions::ProcessStart;

    use super::*;
    use crate::entity::{Approval, Route};

    fn volume(id: &str, mounts: &[&str]) -> Volume {
        serde_json::from_value(serde_json::json!({
            "id": id, "label": null, "mount_paths": mounts,
            "fs_type": "ext4", "kind": "fixed", "total_bytes": 100, "free_bytes": 50,
            "available_to_user_bytes": 50, "is_system": false, "read_only": false,
            "state": {"state": "ready"}, "scan_roots": mounts,
        }))
        .unwrap()
    }

    fn file(path: &str, bytes: u64, pid: u32) -> DeletedOpenFile {
        DeletedOpenFile {
            path: path.into(),
            bytes,
            holder: ProcessTarget {
                pid,
                start: ProcessStart::EpochSeconds(1),
                name: format!("p{pid}"),
                exe_path: None,
            },
            fd: 3,
        }
    }

    fn allowed(_: &ProcessTarget) -> ActionPlan {
        ActionPlan {
            route: Route::Local,
            verdict: Verdict::Allowed,
            approval: Approval::None,
        }
    }

    fn volumes() -> Vec<Volume> {
        vec![volume("root", &["/"]), volume("data", &["/srv/data"])]
    }

    #[test]
    fn files_land_on_the_volume_with_the_longest_mount_prefix() {
        let files = [
            file("/var/log/a.log (deleted)", 10, 1),
            file("/srv/data/db/x (deleted)", 20, 2),
            file("/srv/database/y", 5, 3),
        ];
        let held = Held::build(&files, &volumes(), |_| None, allowed);
        assert_eq!(held.for_volume("data").unwrap().bytes, 20);
        assert_eq!(held.for_volume("root").unwrap().bytes, 15);
        assert_eq!(held.total(), 35);
    }

    #[test]
    fn a_file_held_twice_counts_once_but_lists_both_programs() {
        let files = [file("/var/x", 100, 1), file("/var/x", 100, 2)];
        let held = Held::build(&files, &volumes(), |_| None, allowed);
        let root = held.for_volume("root").unwrap();
        assert_eq!(root.bytes, 100);
        assert_eq!(root.rows.len(), 2);
    }

    #[test]
    fn rows_are_largest_first() {
        let files = [file("/a", 1, 1), file("/b", 9, 2)];
        let held = Held::build(&files, &volumes(), |_| None, allowed);
        let sizes: Vec<u64> = held
            .for_volume("root")
            .unwrap()
            .rows
            .iter()
            .map(|r| r.bytes)
            .collect();
        assert_eq!(sizes, [9, 1]);
    }

    #[test]
    fn a_service_holder_restarts_a_plain_one_ends_and_a_critical_one_neither() {
        let denied = |target: &ProcessTarget| {
            if target.pid == 3 {
                ActionPlan {
                    route: Route::Local,
                    verdict: Verdict::Denied {
                        reason: "Ending this would stop the system".into(),
                    },
                    approval: Approval::None,
                }
            } else {
                allowed(target)
            }
        };
        let files = [file("/a", 3, 1), file("/b", 2, 2), file("/c", 1, 3)];
        let held = Held::build(
            &files,
            &volumes(),
            |pid| (pid == 1 || pid == 3).then(|| "db.service".to_owned()),
            denied,
        );
        let actions: Vec<&HolderAction> = held
            .for_volume("root")
            .unwrap()
            .rows
            .iter()
            .map(|r| &r.action)
            .collect();
        assert_eq!(
            actions[0],
            &HolderAction::RestartService {
                unit: "db.service".into()
            }
        );
        assert_eq!(actions[1], &HolderAction::EndProgram);
        assert!(
            matches!(actions[2], HolderAction::Blocked { reason } if reason.contains("system"))
        );
    }

    #[test]
    fn a_path_outside_every_mount_is_kept_apart() {
        let only_data = vec![volume("data", &["/srv/data"])];
        let held = Held::build(&[file("/tmp/x", 7, 1)], &only_data, |_| None, allowed);
        assert!(held.volumes.is_empty());
        assert_eq!(held.unplaced.bytes, 7);
        assert_eq!(held.total(), 7);
    }
}
