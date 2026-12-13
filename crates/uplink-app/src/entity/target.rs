//! What an action is aimed at and what it does to it.

use uplink_core::DisplayPath;
use uplink_osops::path::LocalPath;
use uplink_proto::actions::{
    ActCommand, DeletePaths, ForceDelete, ForceDeleteFallback, KillMode, KillProcess,
    LockHolderQuery, MeasureTree, ProcessStart, ProcessTarget, ServiceControl, ServiceVerb,
};
use uplink_proto::resources::ProcessStats;

use super::messages::ActionError;
use crate::shell::entity_menu::EntityRef;

/// Folder levels and largest files a folder measurement asks for.
pub const MEASURE_DEPTH: u8 = 2;
pub const MEASURE_TOP_FILES: u16 = 50;

/// A thing the user chose to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityTarget {
    Process(ProcessTarget),
    Service {
        name: String,
        display_name: String,
    },
    /// Files and folders on this computer, already normalised.
    Paths(Vec<LocalPath>),
}

impl EntityTarget {
    /// A process of the Processes screen, whose start time is in epoch seconds.
    pub fn from_process_stats(stats: &ProcessStats) -> Self {
        Self::Process(ProcessTarget {
            pid: stats.pid,
            start: ProcessStart::EpochSeconds(stats.start_time_ticks),
            name: stats.name.clone(),
            exe_path: stats.exe_path.clone(),
        })
    }

    /// A process of the Network screen, whose start time is in the operating system's ticks.
    pub fn from_network_pid(
        pid: u32,
        native_ticks: u64,
        name: impl Into<String>,
        exe_path: Option<String>,
    ) -> Self {
        Self::Process(ProcessTarget {
            pid,
            start: ProcessStart::NativeTicks(native_ticks),
            name: name.into(),
            exe_path,
        })
    }

    /// Files and folders by path; `None` when a path cannot be an absolute local path.
    pub fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let parsed: Option<Vec<LocalPath>> = paths
            .into_iter()
            .map(|path| LocalPath::parse(&DisplayPath::normalise(path)).ok())
            .collect();
        parsed.filter(|paths| !paths.is_empty()).map(Self::Paths)
    }

    /// The target of a menu entity, when it can be acted on.
    pub fn from_entity_ref(entity: &EntityRef) -> Option<Self> {
        match entity {
            EntityRef::File(path) | EntityRef::Folder(path) => {
                Self::from_paths([path.to_string_lossy().as_ref()])
            }
            EntityRef::Process {
                pid,
                start,
                image,
                path,
            } => Some(Self::Process(ProcessTarget {
                pid: *pid,
                start: *start,
                name: image.clone(),
                exe_path: path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            })),
            EntityRef::Service { name, display, .. } => Some(Self::Service {
                name: name.clone(),
                display_name: display.clone(),
            }),
            _ => None,
        }
    }

    /// A short name for titles and toasts.
    pub fn label(&self) -> String {
        match self {
            Self::Process(process) => process.name.clone(),
            Self::Service {
                name, display_name, ..
            } => {
                if display_name.is_empty() {
                    name.clone()
                } else {
                    display_name.clone()
                }
            }
            Self::Paths(paths) => match paths.as_slice() {
                [only] => only
                    .segments()
                    .last()
                    .cloned()
                    .unwrap_or_else(|| only.as_str().to_owned()),
                many => format!("{} items", many.len()),
            },
        }
    }

    pub fn paths(&self) -> &[LocalPath] {
        match self {
            Self::Paths(paths) => paths,
            _ => &[],
        }
    }

    /// The agent command that does `verb` to this target.
    pub fn command(
        &self,
        verb: &EntityVerb,
        options: JobOptions,
    ) -> Result<ActCommand, ActionError> {
        use uplink_proto::actions::ActionErrorCode::Unsupported;
        let mismatch = || ActionError::new(Unsupported, "This action does not apply to this item.");
        let path_strings = || -> Vec<String> {
            self.paths()
                .iter()
                .map(|path| path.as_str().to_owned())
                .collect()
        };
        let command = match (verb, self) {
            (EntityVerb::EndProcess(mode), Self::Process(process)) => {
                ActCommand::KillProcess(KillProcess {
                    target: process.clone(),
                    mode: *mode,
                    acknowledge_warning: options.acknowledged,
                })
            }
            (
                EntityVerb::StopService | EntityVerb::StartService | EntityVerb::RestartService,
                Self::Service { name, .. },
            ) => ActCommand::ControlService(ServiceControl {
                name: name.clone(),
                verb: match verb {
                    EntityVerb::StopService => ServiceVerb::Stop,
                    EntityVerb::StartService => ServiceVerb::Start,
                    _ => ServiceVerb::Restart,
                },
                include_dependents: options.include_dependents,
                acknowledge_warning: options.acknowledged,
            }),
            (EntityVerb::DeletePermanently, Self::Paths(_)) => {
                ActCommand::DeletePaths(DeletePaths {
                    paths: path_strings(),
                    acknowledge_warning: options.acknowledged,
                })
            }
            (EntityVerb::FindLockHolders { .. }, Self::Paths(_)) => {
                ActCommand::FindLockHolders(LockHolderQuery {
                    paths: path_strings(),
                })
            }
            (EntityVerb::ForceDelete(choice), Self::Paths(_)) => {
                ActCommand::ForceDelete(ForceDelete {
                    paths: path_strings(),
                    terminate: choice.terminate.clone(),
                    stop_services: choice.stop_services.clone(),
                    fallback: choice.fallback,
                    acknowledge_warning: options.acknowledged,
                })
            }
            (EntityVerb::MeasureFolder, Self::Paths(paths)) if paths.len() == 1 => {
                ActCommand::MeasureTree(MeasureTree {
                    path: paths[0].as_str().to_owned(),
                    depth: MEASURE_DEPTH,
                    top_files: MEASURE_TOP_FILES,
                })
            }
            _ => return Err(mismatch()),
        };
        command.check_limits().map_err(ActionError::from_failure)?;
        Ok(command)
    }
}

/// What a force delete does beyond deleting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForceDeleteChoice {
    /// Holders the user ticked.
    pub terminate: Vec<ProcessTarget>,
    pub stop_services: Vec<String>,
    pub fallback: ForceDeleteFallback,
}

/// What to do to a target. Every delete is permanent: nothing moves to the Recycle Bin or Trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityVerb {
    EndProcess(KillMode),
    StopService,
    StartService,
    RestartService,
    DeletePermanently,
    FindLockHolders { all_users: bool },
    ForceDelete(ForceDeleteChoice),
    MeasureFolder,
}

impl EntityVerb {
    /// Whether the action changes the machine, as opposed to looking at it.
    pub fn changes_machine(&self) -> bool {
        !matches!(self, Self::FindLockHolders { .. } | Self::MeasureFolder)
    }

    pub fn is_delete(&self) -> bool {
        matches!(self, Self::DeletePermanently | Self::ForceDelete(_))
    }
}

/// What the user confirmed before a job starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobOptions {
    /// The user ticked the warning of the safety policy.
    pub acknowledged: bool,
    /// Stop or restart the services that depend on this one too.
    pub include_dependents: bool,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn stats() -> ProcessStats {
        serde_json::from_value(serde_json::json!({
            "pid": 7, "start_time_ticks": 1_700_000_000u64, "name": "a.exe",
            "exe_path": null, "app_identity_id": null, "cpu_pct": 0.0, "memory_bytes": 0,
            "disk_read_bps": null, "disk_write_bps": null, "gpu_pct": null
        }))
        .unwrap()
    }

    #[test]
    fn each_source_states_its_own_start_unit() {
        let EntityTarget::Process(resources) = EntityTarget::from_process_stats(&stats()) else {
            panic!("process");
        };
        assert_eq!(resources.start, ProcessStart::EpochSeconds(1_700_000_000));
        let EntityTarget::Process(network) =
            EntityTarget::from_network_pid(7, 133_000_000_000_000_000, "a.exe", None)
        else {
            panic!("process");
        };
        assert_eq!(
            network.start,
            ProcessStart::NativeTicks(133_000_000_000_000_000)
        );
    }

    #[test]
    fn menu_entities_convert_and_keep_their_unit() {
        let process = EntityRef::Process {
            pid: 9,
            start: ProcessStart::NativeTicks(5),
            image: "b.exe".into(),
            path: Some(PathBuf::from("C:/x/b.exe")),
        };
        let Some(EntityTarget::Process(target)) = EntityTarget::from_entity_ref(&process) else {
            panic!("process");
        };
        assert_eq!(target.start, ProcessStart::NativeTicks(5));
        let service = EntityRef::Service {
            name: "Spooler".into(),
            display: "Print Spooler".into(),
            path: None,
        };
        assert_eq!(
            EntityTarget::from_entity_ref(&service).unwrap().label(),
            "Print Spooler"
        );
        assert!(
            EntityTarget::from_entity_ref(&EntityRef::Ip("1.1.1.1".parse().unwrap())).is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_paths_are_normalised_before_parsing() {
        let target = EntityTarget::from_paths([r"\\?\C:\Temp\a.txt"]).unwrap();
        assert_eq!(target.paths()[0].as_str(), r"C:\Temp\a.txt");
        assert_eq!(target.label(), "a.txt");
    }

    #[test]
    fn relative_paths_are_not_targets() {
        assert!(EntityTarget::from_paths(["a/b"]).is_none());
        assert!(EntityTarget::from_paths(std::iter::empty()).is_none());
    }

    #[test]
    fn verbs_build_matching_commands_and_reject_mismatches() {
        let service = EntityTarget::Service {
            name: "Spooler".into(),
            display_name: String::new(),
        };
        let command = service
            .command(
                &EntityVerb::RestartService,
                JobOptions {
                    acknowledged: true,
                    include_dependents: true,
                },
            )
            .unwrap();
        let ActCommand::ControlService(control) = command else {
            panic!("service");
        };
        assert_eq!(control.verb, ServiceVerb::Restart);
        assert!(control.include_dependents && control.acknowledge_warning);
        assert!(service
            .command(&EntityVerb::DeletePermanently, JobOptions::default())
            .is_err());
        assert_eq!(service.label(), "Spooler");
    }
}
