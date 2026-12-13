//! The right-click menu of a Storage row: what each kind of row (file, folder, app, service,
//! category, file type) offers, and which entries are enabled, labelled or explained. Pure: the
//! facts a menu needs are gathered by the page and handed in as a [`Subject`].

use std::path::PathBuf;

use uplink_core::entity_policy::Verdict;
use uplink_osops::attribution::{KnownLocation, RunState, Safety, ServiceRuntime};
use uplink_osops::scan::DirId;
use uplink_proto::actions::KillMode;
use uplink_proto::resources::ProcessStats;

use crate::entity::{ActionPlan, Approval, EntityTarget, EntityVerb, ForceDeleteChoice, Route};
use crate::kit::context_menu::{ContextMenu, MenuEntry, MenuItem};
use crate::kit::icon::Icon;
use crate::shell::entity_menu::EntityAction;

pub const NEEDS_APPROVAL: &str = "Needs administrator approval";
pub const BAD_NAME: &str = "This name can't be handled by Arcane Uplink";
pub const SHARED_HOST: &str = "This process hosts other services too; stop the service instead";
pub const NO_PROCESS_LIST: &str = "The list of running programs is not available";
pub const NOT_RUNNING: &str = "Nothing of this app is running";
pub const SERVICE_NOT_RUNNING: &str = "The service is not running";
pub const SERVICE_STATE_UNKNOWN: &str = "The state of the service could not be read";
pub const NO_INSTALL_FOLDER: &str = "The install folder of this app is not known";
pub const NO_PROGRAM_FILE: &str = "The program file is not known";
pub const NO_DATA_FOLDER: &str = "The service names no data folder";
pub const BUSY: &str = "Wait for the running scan or action to finish";

/// What a menu item does: a shell action, a change run through the page's action flow, or
/// something the Storage tab does itself.
#[derive(Debug, Clone)]
pub enum StorageAction {
    Shell(EntityAction),
    Run {
        target: EntityTarget,
        verb: EntityVerb,
    },
    Rescan(DirId),
    Measure(DirId),
    /// Switches to Largest files with a type filter (lowercase extension).
    FilesOfType(String),
    CleanUp {
        title: String,
        known: KnownLocation,
    },
    /// End every listed process of an app, one confirmation each.
    EndApp {
        app: String,
        processes: Vec<EntityTarget>,
    },
    OpenUninstall {
        package_key: String,
        name: String,
    },
}

/// A path as the user sees it and, when the name can be passed on, as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathFacts {
    pub display: String,
    /// `None` when a component is not valid Unicode.
    pub text: Option<String>,
}

impl PathFacts {
    pub fn known(path: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            display: path.clone(),
            text: Some(path),
        }
    }

    fn pathbuf(&self) -> Option<PathBuf> {
        self.text.as_ref().map(PathBuf::from)
    }
}

/// The row a menu is for, with everything the menu needs to know about it.
#[derive(Debug, Clone)]
pub enum Subject {
    File {
        path: PathFacts,
        known: Option<KnownLocation>,
    },
    Folder {
        id: DirId,
        path: PathFacts,
        unreadable: bool,
        known: Option<KnownLocation>,
    },
    App {
        name: String,
        install: Option<PathFacts>,
        program: Option<PathFacts>,
        package_key: Option<String>,
        /// The app's running processes; `None` when the list could not be read.
        processes: Option<Vec<ProcessStats>>,
    },
    Service {
        name: String,
        display: String,
        program: Option<PathFacts>,
        data_dir: Option<PathFacts>,
        runtime: Option<ServiceRuntime>,
        /// The process running the service; `None` when the list could not be read or the
        /// service does not run.
        process: Option<ProcessStats>,
        processes_known: bool,
    },
    Category {
        label: String,
        folder: Option<PathFacts>,
        known: Option<KnownLocation>,
    },
    Type {
        ext: String,
        label: String,
    },
}

/// What the page knows about the moment the menu opens.
pub struct MenuContext<'a> {
    pub windows: bool,
    /// Measuring with administrator rights can be offered.
    pub measure_allowed: bool,
    /// Why scans and changes cannot start now, when they cannot.
    pub busy: Option<&'static str>,
    pub plan: &'a dyn Fn(&EntityTarget, &EntityVerb) -> ActionPlan,
}

pub struct StorageMenu;

impl StorageMenu {
    pub fn build(subject: &Subject, cx: &MenuContext<'_>) -> ContextMenu<StorageAction> {
        let groups = match subject {
            Subject::File { path, known } => Self::file(path, known.as_ref(), cx),
            Subject::Folder {
                id,
                path,
                unreadable,
                known,
            } => Self::folder(*id, path, *unreadable, known.as_ref(), cx),
            Subject::App {
                name,
                install,
                program,
                package_key,
                processes,
            } => Self::app(
                name,
                install.as_ref(),
                program.as_ref(),
                package_key.as_deref(),
                processes.as_deref(),
                cx,
            ),
            Subject::Service {
                name,
                display,
                program,
                data_dir,
                runtime,
                process,
                processes_known,
            } => Self::service(
                name,
                display,
                program.as_ref(),
                data_dir.as_ref(),
                *runtime,
                process.as_ref(),
                *processes_known,
                cx,
            ),
            Subject::Category {
                label,
                folder,
                known,
            } => Self::category(label, folder.as_ref(), known.as_ref()),
            Subject::Type { ext, label } => vec![vec![MenuItem::new(
                format!("Show largest files of this type ({label})"),
                StorageAction::FilesOfType(ext.clone()),
            )
            .icon(Icon::FileText)]],
        };
        let mut menu = ContextMenu::new().header(Self::header(subject));
        for (index, group) in groups.into_iter().filter(|g| !g.is_empty()).enumerate() {
            if index > 0 {
                menu.push(MenuEntry::Separator);
            }
            for item in group {
                menu.push(MenuEntry::Item(item));
            }
        }
        menu.fit_width()
    }

    fn header(subject: &Subject) -> String {
        match subject {
            Subject::File { path, .. } | Subject::Folder { path, .. } => path.display.clone(),
            Subject::App { name, .. } => name.clone(),
            Subject::Service { display, name, .. } => {
                if display.is_empty() {
                    name.clone()
                } else {
                    display.clone()
                }
            }
            Subject::Category { label, .. } => label.clone(),
            Subject::Type { label, .. } => label.clone(),
        }
    }

    fn shell(label: &str, action: EntityAction) -> MenuItem<StorageAction> {
        MenuItem::new(label, StorageAction::Shell(action))
    }

    /// An item that needs a usable path: disabled with the reason when the name cannot be
    /// handled.
    fn with_path(item: MenuItem<StorageAction>, path: &PathFacts) -> MenuItem<StorageAction> {
        if path.text.is_some() {
            item
        } else {
            item.enabled(false).hint(BAD_NAME)
        }
    }

    fn open_folder(label: &str, path: &PathFacts) -> MenuItem<StorageAction> {
        let item = Self::shell(
            label,
            EntityAction::OpenFolder(path.pathbuf().unwrap_or_default()),
        )
        .icon(Icon::FileText);
        Self::with_path(item, path)
    }

    fn reveal(label: &str, path: &PathFacts) -> MenuItem<StorageAction> {
        let item = Self::shell(
            label,
            EntityAction::RevealInFolder(path.pathbuf().unwrap_or_default()),
        )
        .icon(Icon::FileText);
        Self::with_path(item, path)
    }

    fn copy(label: &str, path: &PathFacts, what: &'static str) -> MenuItem<StorageAction> {
        let item = Self::shell(
            label,
            EntityAction::CopyText {
                text: path.text.clone().unwrap_or_default(),
                label: what,
            },
        )
        .icon(Icon::Copy);
        Self::with_path(item, path)
    }

    /// A change on `target`: disabled with the plan's reason when it cannot run, enabled with the
    /// warning or the approval note otherwise. A policy refusal of a managed location says why
    /// the location is managed.
    fn change(
        label: &str,
        icon: Icon,
        target: Option<EntityTarget>,
        verb: EntityVerb,
        known: Option<&KnownLocation>,
        cx: &MenuContext<'_>,
    ) -> MenuItem<StorageAction> {
        let Some(target) = target else {
            return MenuItem::new(
                label,
                StorageAction::Run {
                    target: EntityTarget::Paths(Vec::new()),
                    verb,
                },
            )
            .icon(icon)
            .danger(true)
            .enabled(false)
            .hint(BAD_NAME);
        };
        let plan = (cx.plan)(&target, &verb);
        let item = MenuItem::new(label, StorageAction::Run { target, verb })
            .icon(icon)
            .danger(true);
        if let Some(reason) = cx.busy {
            return item.enabled(false).hint(reason);
        }
        if let Verdict::Denied { reason } = &plan.verdict {
            let managed = known
                .filter(|k| matches!(k.safety, Safety::ManagedBySystem) && !k.hint.is_empty())
                .map_or_else(|| reason.clone(), |k| k.hint.to_owned());
            return item.enabled(false).hint(managed);
        }
        if let Route::Unavailable { reason } = &plan.route {
            return item.enabled(false).hint(reason.clone());
        }
        if let Verdict::Warn { reason } = &plan.verdict {
            return item.hint(reason.clone());
        }
        match plan.approval {
            Approval::None => item,
            _ => item.hint(NEEDS_APPROVAL),
        }
    }

    fn path_target(path: &PathFacts) -> Option<EntityTarget> {
        path.text
            .as_deref()
            .and_then(|text| EntityTarget::from_paths([text]))
    }

    fn lock_holders(path: &PathFacts, cx: &MenuContext<'_>) -> MenuItem<StorageAction> {
        let verb = EntityVerb::FindLockHolders { all_users: false };
        let label = "Find what is using it";
        match Self::path_target(path) {
            Some(target) => {
                let plan = (cx.plan)(&target, &verb);
                let item =
                    MenuItem::new(label, StorageAction::Run { target, verb }).icon(Icon::Info);
                match &plan.route {
                    Route::Unavailable { reason } => item.enabled(false).hint(reason.clone()),
                    _ => item,
                }
            }
            None => MenuItem::new(
                label,
                StorageAction::Run {
                    target: EntityTarget::Paths(Vec::new()),
                    verb,
                },
            )
            .icon(Icon::Info)
            .enabled(false)
            .hint(BAD_NAME),
        }
    }

    fn deletes(
        path: &PathFacts,
        known: Option<&KnownLocation>,
        cx: &MenuContext<'_>,
    ) -> Vec<MenuItem<StorageAction>> {
        vec![
            Self::change(
                "Delete permanently...",
                Icon::Trash,
                Self::path_target(path),
                EntityVerb::DeletePermanently,
                known,
                cx,
            ),
            Self::change(
                "Force delete...",
                Icon::Trash,
                Self::path_target(path),
                EntityVerb::ForceDelete(ForceDeleteChoice::default()),
                known,
                cx,
            ),
        ]
    }

    fn file(
        path: &PathFacts,
        known: Option<&KnownLocation>,
        cx: &MenuContext<'_>,
    ) -> Vec<Vec<MenuItem<StorageAction>>> {
        vec![
            vec![
                Self::reveal("Show in folder", path),
                Self::copy("Copy path", path, "path"),
            ],
            vec![Self::lock_holders(path, cx)],
            Self::deletes(path, known, cx),
        ]
    }

    fn clean_up(label: &str, known: Option<&KnownLocation>) -> Option<MenuItem<StorageAction>> {
        let known = known?;
        matches!(known.safety, Safety::UseTool { .. }).then(|| {
            MenuItem::new(
                "How to clean this up",
                StorageAction::CleanUp {
                    title: label.to_owned(),
                    known: known.clone(),
                },
            )
            .icon(Icon::Info)
        })
    }

    fn folder(
        id: DirId,
        path: &PathFacts,
        unreadable: bool,
        known: Option<&KnownLocation>,
        cx: &MenuContext<'_>,
    ) -> Vec<Vec<MenuItem<StorageAction>>> {
        let mut first = vec![
            Self::open_folder("Open folder", path),
            Self::copy("Copy path", path, "path"),
        ];
        let mut rescan =
            MenuItem::new("Rescan this folder", StorageAction::Rescan(id)).icon(Icon::History);
        if let Some(reason) = cx.busy {
            rescan = rescan.enabled(false).hint(reason);
        }
        first.push(Self::with_path(rescan, path));
        if unreadable && cx.measure_allowed {
            let mut measure = MenuItem::new(
                "Measure with administrator rights",
                StorageAction::Measure(id),
            )
            .icon(Icon::Cpu)
            .hint(NEEDS_APPROVAL);
            if let Some(reason) = cx.busy {
                measure = measure.enabled(false).hint(reason);
            }
            first.push(Self::with_path(measure, path));
        }
        if let Some(item) = Self::clean_up(&path.display, known) {
            first.push(item);
        }
        vec![
            first,
            vec![Self::lock_holders(path, cx)],
            Self::deletes(path, known, cx),
        ]
    }

    fn app(
        name: &str,
        install: Option<&PathFacts>,
        program: Option<&PathFacts>,
        package_key: Option<&str>,
        processes: Option<&[ProcessStats]>,
        cx: &MenuContext<'_>,
    ) -> Vec<Vec<MenuItem<StorageAction>>> {
        let missing =
            |item: MenuItem<StorageAction>, reason: &'static str| item.enabled(false).hint(reason);
        let open = match install {
            Some(path) => Self::open_folder("Open install folder", path),
            None => missing(
                Self::shell(
                    "Open install folder",
                    EntityAction::OpenFolder(PathBuf::new()),
                )
                .icon(Icon::FileText),
                NO_INSTALL_FOLDER,
            ),
        };
        let show = match program {
            Some(path) => Self::reveal("Show program file", path),
            None => missing(
                Self::shell(
                    "Show program file",
                    EntityAction::RevealInFolder(PathBuf::new()),
                )
                .icon(Icon::FileText),
                NO_PROGRAM_FILE,
            ),
        };
        let copy = match install {
            Some(path) => Self::copy("Copy install path", path, "path"),
            None => missing(
                Self::shell(
                    "Copy install path",
                    EntityAction::CopyText {
                        text: String::new(),
                        label: "path",
                    },
                )
                .icon(Icon::Copy),
                NO_INSTALL_FOLDER,
            ),
        };
        let kill = if cx.windows {
            KillMode::Force
        } else {
            KillMode::Graceful
        };
        let end = Self::end_app(name, processes, kill, cx);
        let uninstall = match package_key {
            Some(key) => MenuItem::new(
                "Open uninstall entry",
                StorageAction::OpenUninstall {
                    package_key: key.to_owned(),
                    name: name.to_owned(),
                },
            )
            .icon(Icon::Package),
            None => missing(
                MenuItem::new(
                    "Open uninstall entry",
                    StorageAction::OpenUninstall {
                        package_key: String::new(),
                        name: name.to_owned(),
                    },
                )
                .icon(Icon::Package),
                "This app is not in the installed software list",
            ),
        };
        vec![vec![open, show], vec![end, uninstall], vec![copy]]
    }

    fn end_app(
        name: &str,
        processes: Option<&[ProcessStats]>,
        kill: KillMode,
        cx: &MenuContext<'_>,
    ) -> MenuItem<StorageAction> {
        let placeholder = |label: String, reason: &'static str| {
            MenuItem::new(
                label,
                StorageAction::EndApp {
                    app: name.to_owned(),
                    processes: Vec::new(),
                },
            )
            .icon(Icon::X)
            .danger(true)
            .enabled(false)
            .hint(reason)
        };
        let Some(processes) = processes else {
            return placeholder(format!("End {name}"), NO_PROCESS_LIST);
        };
        if processes.is_empty() {
            return placeholder(format!("End {name}"), NOT_RUNNING);
        }
        let count = processes.len();
        let label = format!(
            "End {name} ({count} {})",
            if count == 1 { "process" } else { "processes" }
        );
        let targets: Vec<EntityTarget> = processes
            .iter()
            .map(EntityTarget::from_process_stats)
            .collect();
        let verb = EntityVerb::EndProcess(kill);
        let plan = (cx.plan)(&targets[0], &verb);
        let item = MenuItem::new(
            label,
            StorageAction::EndApp {
                app: name.to_owned(),
                processes: targets,
            },
        )
        .icon(Icon::X)
        .danger(true);
        if let Some(reason) = cx.busy {
            return item.enabled(false).hint(reason);
        }
        if let Verdict::Denied { reason } = &plan.verdict {
            return item.enabled(false).hint(reason.clone());
        }
        if let Route::Unavailable { reason } = &plan.route {
            return item.enabled(false).hint(reason.clone());
        }
        match plan.approval {
            Approval::None => item,
            _ => item.hint(NEEDS_APPROVAL),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn service(
        name: &str,
        display: &str,
        program: Option<&PathFacts>,
        data_dir: Option<&PathFacts>,
        runtime: Option<ServiceRuntime>,
        process: Option<&ProcessStats>,
        processes_known: bool,
        cx: &MenuContext<'_>,
    ) -> Vec<Vec<MenuItem<StorageAction>>> {
        let target = EntityTarget::Service {
            name: name.to_owned(),
            display_name: display.to_owned(),
        };
        let change = |label: &str, icon: Icon, verb: EntityVerb| {
            Self::change(label, icon, Some(target.clone()), verb, None, cx)
        };
        let mut control = Vec::new();
        match runtime.map(|r| r.state) {
            Some(RunState::Running) => {
                control.push(change(
                    "Stop service",
                    Icon::Square,
                    EntityVerb::StopService,
                ));
                control.push(change(
                    "Restart service",
                    Icon::History,
                    EntityVerb::RestartService,
                ));
            }
            Some(RunState::Stopped) => {
                control.push(change(
                    "Start service",
                    Icon::Download,
                    EntityVerb::StartService,
                ));
            }
            Some(RunState::Changing) | None => {
                for (label, verb) in [
                    ("Stop service", EntityVerb::StopService),
                    ("Restart service", EntityVerb::RestartService),
                ] {
                    control.push(
                        Self::change(label, Icon::Square, None, verb, None, cx)
                            .hint(SERVICE_STATE_UNKNOWN),
                    );
                }
            }
        }
        let kill = if cx.windows {
            KillMode::Force
        } else {
            KillMode::Graceful
        };
        control.push(Self::end_service_process(
            runtime,
            process,
            processes_known,
            kill,
            cx,
        ));

        let show = match program {
            Some(path) => Self::reveal("Show program file", path),
            None => Self::shell(
                "Show program file",
                EntityAction::RevealInFolder(PathBuf::new()),
            )
            .icon(Icon::FileText)
            .enabled(false)
            .hint(NO_PROGRAM_FILE),
        };
        let data = match data_dir {
            Some(path) => Self::open_folder("Open data folder", path),
            None => Self::shell("Open data folder", EntityAction::OpenFolder(PathBuf::new()))
                .icon(Icon::FileText)
                .enabled(false)
                .hint(NO_DATA_FOLDER),
        };
        let copy = Self::shell(
            "Copy service name",
            EntityAction::CopyText {
                text: name.to_owned(),
                label: "name",
            },
        )
        .icon(Icon::Copy);
        vec![control, vec![show, data], vec![copy]]
    }

    fn end_service_process(
        runtime: Option<ServiceRuntime>,
        process: Option<&ProcessStats>,
        processes_known: bool,
        kill: KillMode,
        cx: &MenuContext<'_>,
    ) -> MenuItem<StorageAction> {
        let label = "End service process";
        let blocked = |reason: &'static str| {
            MenuItem::new(
                label,
                StorageAction::Run {
                    target: EntityTarget::Paths(Vec::new()),
                    verb: EntityVerb::EndProcess(kill),
                },
            )
            .icon(Icon::X)
            .danger(true)
            .enabled(false)
            .hint(reason)
        };
        let Some(runtime) = runtime else {
            return blocked(SERVICE_STATE_UNKNOWN);
        };
        if runtime.shared_host {
            return blocked(SHARED_HOST);
        }
        if runtime.state != RunState::Running {
            return blocked(SERVICE_NOT_RUNNING);
        }
        if !processes_known {
            return blocked(NO_PROCESS_LIST);
        }
        let Some(process) = process else {
            return blocked(SERVICE_NOT_RUNNING);
        };
        Self::change(
            label,
            Icon::X,
            Some(EntityTarget::from_process_stats(process)),
            EntityVerb::EndProcess(kill),
            None,
            cx,
        )
    }

    fn category(
        label: &str,
        folder: Option<&PathFacts>,
        known: Option<&KnownLocation>,
    ) -> Vec<Vec<MenuItem<StorageAction>>> {
        let mut group = Vec::new();
        if let Some(path) = folder {
            group.push(Self::open_folder("Open folder", path));
        }
        if let Some(item) = Self::clean_up(label, known) {
            group.push(item);
        } else if let Some(known) = known.filter(|k| !k.hint.is_empty()) {
            group.push(
                MenuItem::new(
                    "How to clean this up",
                    StorageAction::CleanUp {
                        title: label.to_owned(),
                        known: known.clone(),
                    },
                )
                .icon(Icon::Info),
            );
        }
        let mut copy = Vec::new();
        if let Some(path) = folder {
            copy.push(Self::copy("Copy path", path, "path"));
        }
        vec![group, copy]
    }
}

/// The processes whose program lies under `location`: case-insensitive on Windows, exact on
/// Linux, and only whole path components (`C:\Apps\Foo` does not cover `C:\Apps\FooBar`).
pub fn processes_under<'a>(
    location: &str,
    processes: &'a [ProcessStats],
    windows: bool,
) -> Vec<&'a ProcessStats> {
    let base = normalise(location, windows);
    if base.is_empty() {
        return Vec::new();
    }
    processes
        .iter()
        .filter(|process| {
            let Some(exe) = process.exe_path.as_deref() else {
                return false;
            };
            let exe = normalise(exe, windows);
            exe == base
                || exe
                    .strip_prefix(base.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .collect()
}

/// A path as `/`-separated text without a trailing separator, lowercase on Windows.
fn normalise(path: &str, windows: bool) -> String {
    let mut text = path.trim().trim_matches('"').replace('\\', "/");
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    if windows {
        text = text.to_lowercase();
    }
    text
}

#[cfg(test)]
mod tests {
    use uplink_osops::attribution::Category;
    use uplink_proto::actions::ProcessStart;

    use super::*;

    fn open_plan(_: &EntityTarget, _: &EntityVerb) -> ActionPlan {
        ActionPlan {
            route: Route::Local,
            verdict: Verdict::Allowed,
            approval: Approval::None,
        }
    }

    fn cx<'a>(plan: &'a dyn Fn(&EntityTarget, &EntityVerb) -> ActionPlan) -> MenuContext<'a> {
        MenuContext {
            windows: true,
            measure_allowed: true,
            busy: None,
            plan,
        }
    }

    fn labels(menu: &ContextMenu<StorageAction>) -> Vec<String> {
        menu.entries()
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(item) => Some(item.label.clone()),
                MenuEntry::Separator => Some("-".to_owned()),
                MenuEntry::Header(_) => None,
            })
            .collect()
    }

    fn item<'a>(
        menu: &'a ContextMenu<StorageAction>,
        label: &str,
    ) -> Option<&'a MenuItem<StorageAction>> {
        menu.entries().iter().find_map(|entry| match entry {
            MenuEntry::Item(item) if item.label == label => Some(item),
            _ => None,
        })
    }

    fn file_subject() -> Subject {
        Subject::File {
            path: PathFacts::known(if cfg!(windows) {
                r"C:\data\big.iso"
            } else {
                "/data/big.iso"
            }),
            known: None,
        }
    }

    fn folder_subject(unreadable: bool, path: PathFacts) -> Subject {
        Subject::Folder {
            id: DirId(3),
            path,
            unreadable,
            known: None,
        }
    }

    fn process(pid: u32, exe: &str) -> ProcessStats {
        serde_json::from_value(serde_json::json!({
            "pid": pid, "start_time_ticks": 1_700_000_000u64, "name": "app.exe",
            "exe_path": exe, "app_identity_id": null, "cpu_pct": 0.0, "memory_bytes": 0,
            "disk_read_bps": null, "disk_write_bps": null, "gpu_pct": null
        }))
        .unwrap()
    }

    #[test]
    fn a_file_row_has_exactly_the_file_items_in_order() {
        let menu = StorageMenu::build(&file_subject(), &cx(&open_plan));
        assert_eq!(
            labels(&menu),
            [
                "Show in folder",
                "Copy path",
                "-",
                "Find what is using it",
                "-",
                "Delete permanently...",
                "Force delete..."
            ]
        );
    }

    #[test]
    fn a_folder_offers_measure_only_when_unreadable_and_allowed() {
        let path = PathFacts::known(r"C:\vault");
        let readable = StorageMenu::build(&folder_subject(false, path.clone()), &cx(&open_plan));
        assert!(item(&readable, "Measure with administrator rights").is_none());

        let unreadable = StorageMenu::build(&folder_subject(true, path.clone()), &cx(&open_plan));
        let measure = item(&unreadable, "Measure with administrator rights").unwrap();
        assert!(measure.enabled);
        assert_eq!(measure.hint.as_deref(), Some(NEEDS_APPROVAL));

        let mut denied = cx(&open_plan);
        denied.measure_allowed = false;
        let hidden = StorageMenu::build(&folder_subject(true, path), &denied);
        assert!(item(&hidden, "Measure with administrator rights").is_none());
    }

    #[test]
    fn a_denied_path_disables_both_deletes_with_the_policy_reason() {
        let plan = |_: &EntityTarget, verb: &EntityVerb| ActionPlan {
            route: Route::Local,
            verdict: if verb.is_delete() {
                Verdict::denied("Windows needs this folder")
            } else {
                Verdict::Allowed
            },
            approval: Approval::None,
        };
        let menu = StorageMenu::build(&file_subject(), &cx(&plan));
        for label in ["Delete permanently...", "Force delete..."] {
            let item = item(&menu, label).unwrap();
            assert!(!item.enabled, "{label}");
            assert_eq!(item.hint.as_deref(), Some("Windows needs this folder"));
        }
        assert!(item(&menu, "Show in folder").unwrap().enabled);
    }

    #[test]
    fn a_warned_path_stays_enabled_with_the_warning() {
        let plan = |_: &EntityTarget, _: &EntityVerb| ActionPlan {
            route: Route::Local,
            verdict: Verdict::warn("Programs may stop working"),
            approval: Approval::None,
        };
        let menu = StorageMenu::build(&file_subject(), &cx(&plan));
        let delete = item(&menu, "Delete permanently...").unwrap();
        assert!(delete.enabled);
        assert_eq!(delete.hint.as_deref(), Some("Programs may stop working"));
    }

    #[test]
    fn privileged_items_stay_enabled_with_the_approval_hint_unless_unavailable() {
        let approval = |_: &EntityTarget, _: &EntityVerb| ActionPlan {
            route: Route::ElevatedHelper,
            verdict: Verdict::Allowed,
            approval: Approval::UacConsent,
        };
        let menu = StorageMenu::build(&file_subject(), &cx(&approval));
        let delete = item(&menu, "Delete permanently...").unwrap();
        assert!(delete.enabled);
        assert_eq!(delete.hint.as_deref(), Some(NEEDS_APPROVAL));

        let unavailable = |_: &EntityTarget, _: &EntityVerb| ActionPlan {
            route: Route::Unavailable {
                reason: "The Arcane Uplink service is not connected".into(),
            },
            verdict: Verdict::Allowed,
            approval: Approval::None,
        };
        let menu = StorageMenu::build(&file_subject(), &cx(&unavailable));
        let delete = item(&menu, "Delete permanently...").unwrap();
        assert!(!delete.enabled);
        assert_eq!(
            delete.hint.as_deref(),
            Some("The Arcane Uplink service is not connected")
        );
    }

    #[test]
    fn a_name_that_is_not_unicode_disables_the_path_items() {
        let path = PathFacts {
            display: "/data/caf\u{fffd}".into(),
            text: None,
        };
        let menu = StorageMenu::build(&folder_subject(false, path), &cx(&open_plan));
        for label in [
            "Open folder",
            "Copy path",
            "Rescan this folder",
            "Find what is using it",
            "Delete permanently...",
            "Force delete...",
        ] {
            let item = item(&menu, label).unwrap();
            assert!(!item.enabled, "{label}");
            assert_eq!(item.hint.as_deref(), Some(BAD_NAME), "{label}");
        }
    }

    #[test]
    fn no_item_mentions_the_recycle_bin_or_trash() {
        let subjects = [
            file_subject(),
            folder_subject(true, PathFacts::known(r"C:\vault")),
            Subject::Type {
                ext: "iso".into(),
                label: ".iso".into(),
            },
        ];
        for subject in &subjects {
            let menu = StorageMenu::build(subject, &cx(&open_plan));
            for label in labels(&menu) {
                let lower = label.to_lowercase();
                assert!(
                    !lower.contains("recycle") && !lower.contains("trash"),
                    "{label}"
                );
            }
        }
    }

    fn service_subject(runtime: Option<ServiceRuntime>, shared: bool) -> Subject {
        let process = runtime
            .and_then(|r| r.pid)
            .map(|pid| process(pid, r"C:\svc\svc.exe"));
        Subject::Service {
            name: "svc".into(),
            display: "Service".into(),
            program: Some(PathFacts::known(r"C:\svc\svc.exe")),
            data_dir: None,
            runtime: runtime.map(|r| ServiceRuntime {
                shared_host: shared,
                ..r
            }),
            process,
            processes_known: true,
        }
    }

    #[test]
    fn a_running_service_shows_stop_and_restart_and_a_stopped_one_start() {
        let running = ServiceRuntime {
            state: RunState::Running,
            pid: Some(10),
            shared_host: false,
        };
        let menu = StorageMenu::build(&service_subject(Some(running), false), &cx(&open_plan));
        assert!(item(&menu, "Stop service").unwrap().enabled);
        assert!(item(&menu, "Restart service").unwrap().enabled);
        assert!(item(&menu, "Start service").is_none());
        assert!(item(&menu, "End service process").unwrap().enabled);

        let stopped = ServiceRuntime {
            state: RunState::Stopped,
            pid: None,
            shared_host: false,
        };
        let menu = StorageMenu::build(&service_subject(Some(stopped), false), &cx(&open_plan));
        assert!(item(&menu, "Start service").unwrap().enabled);
        assert!(item(&menu, "Stop service").is_none());
        assert!(!item(&menu, "End service process").unwrap().enabled);
    }

    #[test]
    fn a_shared_host_disables_ending_the_service_process() {
        let running = ServiceRuntime {
            state: RunState::Running,
            pid: Some(10),
            shared_host: false,
        };
        let menu = StorageMenu::build(&service_subject(Some(running), true), &cx(&open_plan));
        let end = item(&menu, "End service process").unwrap();
        assert!(!end.enabled);
        assert_eq!(end.hint.as_deref(), Some(SHARED_HOST));
        assert!(item(&menu, "Stop service").unwrap().enabled);
    }

    #[test]
    fn an_app_lists_the_processes_it_would_end() {
        let subject = Subject::App {
            name: "Foo".into(),
            install: Some(PathFacts::known(r"C:\Apps\Foo")),
            program: None,
            package_key: Some("reg:foo".into()),
            processes: Some(vec![
                process(1, r"C:\Apps\Foo\foo.exe"),
                process(2, r"C:\Apps\Foo\h.exe"),
            ]),
        };
        let menu = StorageMenu::build(&subject, &cx(&open_plan));
        let end = item(&menu, "End Foo (2 processes)").unwrap();
        assert!(end.enabled);
        assert!(
            matches!(&end.action, StorageAction::EndApp { processes, .. } if processes.len() == 2)
        );
        assert!(!item(&menu, "Show program file").unwrap().enabled);
        assert!(item(&menu, "Open uninstall entry").unwrap().enabled);
    }

    #[test]
    fn only_processes_inside_the_install_location_are_listed() {
        let all = [
            process(1, r"C:\Apps\Foo\foo.exe"),
            process(2, r"c:\apps\foo\bin\worker.exe"),
            process(3, r"C:\Apps\FooBar\x.exe"),
            process(4, r"C:\Other\foo.exe"),
        ];
        let pids = |list: Vec<&ProcessStats>| list.iter().map(|p| p.pid).collect::<Vec<_>>();
        assert_eq!(pids(processes_under(r"C:\Apps\Foo", &all, true)), [1, 2]);
        assert_eq!(pids(processes_under(r"C:\Apps\Foo\", &all, true)), [1, 2]);
        assert_eq!(pids(processes_under(r"C:\Apps\Foo", &all, false)), [1]);
    }

    #[test]
    fn a_category_offers_the_cleanup_dialog_when_it_has_advice() {
        let known = KnownLocation {
            pattern: "/var/lib/docker".into(),
            category: Category::ContainersAndVms,
            safety: Safety::UseTool {
                command: Some("docker system prune"),
            },
            label: "Docker",
            hint: "Removes unused data",
        };
        let subject = Subject::Category {
            label: "Containers".into(),
            folder: Some(PathFacts::known("/var/lib/docker")),
            known: Some(known),
        };
        let menu = StorageMenu::build(&subject, &cx(&open_plan));
        assert_eq!(
            labels(&menu),
            ["Open folder", "How to clean this up", "-", "Copy path"]
        );
    }

    #[test]
    fn a_busy_page_disables_changes_and_rescans() {
        let mut busy = cx(&open_plan);
        busy.busy = Some(BUSY);
        let menu = StorageMenu::build(&folder_subject(false, PathFacts::known("/data")), &busy);
        for label in [
            "Rescan this folder",
            "Delete permanently...",
            "Force delete...",
        ] {
            assert!(!item(&menu, label).unwrap().enabled, "{label}");
        }
        assert!(item(&menu, "Copy path").unwrap().enabled);
    }

    #[test]
    fn start_times_use_the_resources_unit() {
        let target = EntityTarget::from_process_stats(&process(5, "x"));
        let EntityTarget::Process(process) = target else {
            panic!("process")
        };
        assert_eq!(process.start, ProcessStart::EpochSeconds(1_700_000_000));
    }
}
