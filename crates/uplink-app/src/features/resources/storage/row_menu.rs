//! The Storage tab's side of the explorer: keeping it in step with the open scan, opening the
//! row menus, running what they choose and applying what finished actions did to the tree.

use std::sync::Arc;

use iced::Task;
use uplink_host::shell_actions::Reveal;
use uplink_osops::attribution::{KnownLocation, ServiceLocation, ServiceLocations, ServiceRuntime};
use uplink_osops::scan::{DirFlags, DirId, NodeRef, ScanSource, ScanTree};
use uplink_proto::actions::{JobResult, KillMode};
use uplink_proto::installs::PackageRecord;
use uplink_proto::resources::{
    Command, ProcessSort, ProcessStats, ReadCommand, Response, MAX_PROCESS_LIMIT,
};

use super::attribution::GroupKey;
use super::cleanup_hint::CleanupHint;
#[cfg(target_os = "linux")]
use super::deleted_open;
use super::explorer::edit::apply_delete;
use super::explorer::measure::tree_of;
use super::explorer::rescan::{RescanEnd, RescanEvent, RescanRun};
use super::explorer::rows::{Row, RowKey};
use super::explorer::search::{self, SearchRequest};
use super::explorer::{self, Event, RescanStatus, Source, View, ViewInfo};
use super::menu::{
    processes_under, MenuContext, PathFacts, StorageAction, StorageMenu, Subject, BUSY,
};
use super::{Message, Pending, State};
use crate::config::keys;
use crate::entity::{Approval, EntityTarget, EntityVerb, FlowOutcome};
use crate::features::resources::live::client::ResourcesClient;
use crate::features::FeatureMessage;
use crate::format::units::format_size;
use crate::kit::toast::ToastOptions;
use crate::kit::uninstall_dialog::UninstallDialog;
use crate::platform::uninstall::UninstallEntry;
use crate::shell::app::Message as ShellMessage;
use crate::shell::ctx::AppCtx;
use crate::shell::entity_menu::EntityMenuRequest;

/// The installed apps and services the roll-ups were joined with, kept for the row menus.
#[derive(Debug, Default)]
pub struct Lookups {
    pub inventory: Vec<PackageRecord>,
    pub services: Vec<ServiceLocation>,
}

impl Lookups {
    fn record(&self, key: &str) -> Option<&PackageRecord> {
        self.inventory.iter().find(|record| record.key.0 == key)
    }

    fn service(&self, name: &str) -> Option<&ServiceLocation> {
        self.services.iter().find(|service| service.name == name)
    }
}

/// What a menu needs that is read when it opens.
#[derive(Debug, Clone, Default)]
pub struct MenuPrep {
    pub runtime: Option<ServiceRuntime>,
    pub processes: Option<Vec<ProcessStats>>,
}

/// A rescan in flight.
pub struct ActiveRescan {
    pub id: u64,
    pub dir: DirId,
    pub volume: String,
    pub name: String,
    pub detail: String,
    /// Dropping the run cancels it.
    pub _run: RescanRun,
}

/// The sentence that says which prompt follows a confirmed administrator action.
pub fn approval_line(approval: Approval) -> &'static str {
    match approval {
        Approval::None => "",
        Approval::UacConsent => "Windows asks you to approve this.",
        Approval::UacCredentials => "Windows asks for an administrator's password.",
        Approval::Polkit => "You are asked to authenticate.",
    }
}

fn path_facts_of_dir(tree: &ScanTree, id: DirId) -> PathFacts {
    PathFacts {
        display: tree.path(id).to_string_lossy().into_owned(),
        text: tree.utf8_path(id),
    }
}

fn path_facts_of_file(tree: &ScanTree, id: uplink_osops::scan::FileId) -> PathFacts {
    PathFacts {
        display: tree.file_path(id).to_string_lossy().into_owned(),
        text: tree.utf8_file_path(id),
    }
}

impl State {
    fn kill_mode(&self) -> KillMode {
        if self.model.env.windows {
            KillMode::Force
        } else {
            KillMode::Graceful
        }
    }

    fn measure_allowed(&self, tree: &ScanTree) -> bool {
        let Some(root) = tree.root_ids().first().map(|id| tree.path(*id)) else {
            return false;
        };
        root.to_str()
            .and_then(|root| EntityTarget::from_paths([root]))
            .is_some_and(|target| {
                !self
                    .flow
                    .actions()
                    .plan(&target, &EntityVerb::MeasureFolder)
                    .route
                    .is_unavailable()
            })
    }

    /// Brings the explorer in line with the open scan; run after every message.
    pub(super) fn sync_explorer(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        let mut tasks = Vec::new();
        if let Some(tree) = self.model.sync_selected_tree_mode() {
            self.explorer.tree_changed(&tree);
            if let Some(id) = self.model.selected.clone() {
                tasks.push(self.attribute(id, tree));
            }
        }
        let windows = self.model.env.windows;
        let mode = self.model.size_mode;
        let Some(view) = self.model.selected_view() else {
            return Task::batch(tasks);
        };
        let Some(ready) = view.ready() else {
            return Task::batch(tasks);
        };
        let source = Source {
            volume: view.key(),
            scan: ready,
            mode,
            unaccounted: view.unaccounted(ready.totals.alloc),
            measure_allowed: self.measure_allowed(&ready.tree),
            windows,
        };
        let event = self.explorer.refresh(&source);
        if let Some(event) = event {
            tasks.push(self.handle_event(event, ctx));
        }
        tasks.push(self.explorer.scroll_task());
        Task::batch(tasks)
    }

    pub(super) fn explorer_info(&self) -> ViewInfo {
        ViewInfo {
            rescan: self.rescan.as_ref().map(|rescan| RescanStatus {
                folder: rescan.name.clone(),
                detail: rescan.detail.clone(),
            }),
        }
    }

    pub(super) fn handle_event(&mut self, event: Event, ctx: &mut AppCtx) -> Task<Message> {
        match event {
            Event::None => Task::none(),
            Event::Debounce(generation) => Task::perform(
                async { tokio::time::sleep(explorer::SEARCH_DELAY).await },
                move |()| Message::Explorer(explorer::Message::SearchDue(generation)),
            ),
            Event::Search {
                generation,
                version,
                request,
            } => self.run_search(generation, version, request),
            Event::Menu { row, trigger } => self.open_row_menu(row, trigger, ctx),
            Event::Measure(id) => {
                self.pending = Some(Pending::ConfirmMeasure(id));
                Task::none()
            }
            Event::Rescan(id) => self.start_rescan(id, ctx),
            Event::CancelRescan => {
                self.rescan = None;
                Task::none()
            }
            Event::Copied(copied) => {
                ctx.toast(copied.toast());
                copied.write()
            }
            Event::ViewChanged(view) => {
                ctx.set_ui_state(
                    keys::STORAGE_VIEW,
                    view.slug().to_string(),
                    "folders".to_string(),
                );
                Task::none()
            }
        }
    }

    fn run_search(&self, generation: u64, version: u64, request: SearchRequest) -> Task<Message> {
        let Some(ready) = self.model.selected_view().and_then(|view| view.ready()) else {
            return Task::none();
        };
        let (tree, attribution) = (ready.tree.clone(), ready.attribution.clone());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    search::run(&tree, attribution.as_deref(), &request)
                })
                .await
                .ok()
            },
            move |outcome| match outcome {
                Some(outcome) => Message::Explorer(explorer::Message::Searched {
                    generation,
                    version,
                    outcome: Arc::new(outcome),
                }),
                None => Message::Noop,
            },
        )
    }

    // ---- menus ----

    pub(super) fn open_row_menu(
        &mut self,
        index: usize,
        trigger: crate::kit::context_area::ContextTrigger,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(row) = self.explorer.row(index).cloned() else {
            return Task::none();
        };
        let needs_prep = matches!(
            row.key,
            RowKey::Group(GroupKey::App(_)) | RowKey::Group(GroupKey::Service(_))
        );
        if !needs_prep {
            self.show_menu(&row, trigger, &MenuPrep::default(), ctx);
            return Task::none();
        }
        let service = match row.key {
            RowKey::Group(GroupKey::Service(index)) => self
                .model
                .selected_view()
                .and_then(|view| view.ready())
                .and_then(|ready| ready.attribution.as_deref())
                .and_then(|attribution| attribution.service(index))
                .map(|service| service.name.clone()),
            _ => None,
        };
        let client = ResourcesClient::new(self.host.clone());
        let key = row.key.clone();
        Task::perform(
            async move {
                let runtime = match service {
                    Some(name) => {
                        tokio::task::spawn_blocking(move || ServiceLocations::runtime(&name))
                            .await
                            .ok()
                            .flatten()
                    }
                    None => None,
                };
                let processes = match client
                    .call(Command::Read(ReadCommand::Processes {
                        sort: ProcessSort::Memory,
                        limit: MAX_PROCESS_LIMIT,
                    }))
                    .await
                {
                    Ok(Response::Processes(processes)) => Some(processes),
                    _ => None,
                };
                MenuPrep { runtime, processes }
            },
            move |prep| Message::Prepared {
                key: key.clone(),
                trigger,
                prep: Arc::new(prep),
            },
        )
    }

    pub(super) fn on_prepared(
        &mut self,
        key: &RowKey,
        trigger: crate::kit::context_area::ContextTrigger,
        prep: &MenuPrep,
        ctx: &mut AppCtx,
    ) {
        let row = self
            .explorer
            .rows()
            .iter()
            .find(|row| &row.key == key)
            .cloned();
        if let Some(row) = row {
            self.show_menu(&row, trigger, prep, ctx);
        }
    }

    fn show_menu(
        &self,
        row: &Row,
        trigger: crate::kit::context_area::ContextTrigger,
        prep: &MenuPrep,
        ctx: &mut AppCtx,
    ) {
        let Some(subject) = self.subject_for(row, prep) else {
            return;
        };
        let actions = self.flow.actions();
        let plan = |target: &EntityTarget, verb: &EntityVerb| actions.plan(target, verb);
        let measure_allowed = self
            .model
            .selected_view()
            .and_then(|view| view.ready())
            .is_some_and(|ready| self.measure_allowed(&ready.tree));
        let menu = StorageMenu::build(
            &subject,
            &MenuContext {
                windows: self.model.env.windows,
                measure_allowed,
                busy: (self.rescan.is_some() || self.flow.is_open()).then_some(BUSY),
                plan: &plan,
            },
        )
        .map(|action| match action {
            StorageAction::Shell(action) => ShellMessage::EntityAction(action),
            other => ShellMessage::Feature(Box::new(FeatureMessage::Resources(
                super::super::Message::Storage(Message::Menu(other)),
            ))),
        });
        ctx.request_entity_menu(EntityMenuRequest::custom(menu, trigger));
    }

    fn subject_for(&self, row: &Row, prep: &MenuPrep) -> Option<Subject> {
        let ready = self.model.selected_view()?.ready()?;
        let tree: &ScanTree = &ready.tree;
        let attribution = ready.attribution.as_deref();
        let windows = self.model.env.windows;
        let folder = |id: DirId| -> Option<Subject> {
            let node = tree.node(id);
            if node
                .flags
                .intersects(DirFlags::SYSTEM_METADATA | DirFlags::UNPLACED)
            {
                return None;
            }
            Some(Subject::Folder {
                id,
                path: path_facts_of_dir(tree, id),
                unreadable: node.flags.contains(DirFlags::UNREADABLE)
                    && !self.explorer.measured().contains(&id),
                known: attribution.and_then(|a| a.for_dir(id).known.cloned()),
            })
        };
        let file = |id| Subject::File {
            path: path_facts_of_file(tree, id),
            known: attribution.and_then(|a| a.for_file(id, tree).known.cloned()),
        };
        match &row.key {
            RowKey::Dir(id) | RowKey::GroupNode(_, NodeRef::Dir(id)) => folder(*id),
            RowKey::File(id) | RowKey::GroupNode(_, NodeRef::File(id)) => Some(file(*id)),
            RowKey::Ext(ext) => Some(Subject::Type {
                ext: ext.clone(),
                label: row.name.clone(),
            }),
            RowKey::Group(GroupKey::App(index)) => {
                let app = attribution?.app(*index)?;
                let record = app
                    .package_key
                    .as_deref()
                    .and_then(|key| self.lookups.record(key));
                let install = record
                    .and_then(|record| record.install_location.as_deref())
                    .map(|path| path.trim().trim_matches('"').to_owned())
                    .filter(|path| !path.is_empty());
                let processes = prep.processes.as_ref().map(|all| {
                    install
                        .as_deref()
                        .map(|location| {
                            processes_under(location, all, windows)
                                .into_iter()
                                .cloned()
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                });
                let program = processes
                    .as_ref()
                    .and_then(|list| list.iter().find_map(|p| p.exe_path.clone()))
                    .or_else(|| record.and_then(uninstaller_program))
                    .map(PathFacts::known);
                Some(Subject::App {
                    name: app.name.clone(),
                    // A share named by a package record must not be opened.
                    install: install
                        .filter(|path| !Reveal::is_network(path))
                        .map(PathFacts::known),
                    program,
                    package_key: record.map(|record| record.key.0.clone()),
                    processes,
                })
            }
            RowKey::Group(GroupKey::Service(index)) => {
                let service = attribution?.service(*index)?;
                let location = self.lookups.service(&service.name);
                let process = prep
                    .runtime
                    .and_then(|runtime| runtime.pid)
                    .and_then(|pid| {
                        prep.processes
                            .as_ref()
                            .and_then(|all| all.iter().find(|p| p.pid == pid).cloned())
                    });
                Some(Subject::Service {
                    name: service.name.clone(),
                    display: service.display_name.clone(),
                    program: location
                        .and_then(|l| l.binary.clone())
                        .map(PathFacts::known),
                    data_dir: location
                        .and_then(|l| l.data_dirs.first().cloned())
                        .map(PathFacts::known),
                    runtime: prep.runtime,
                    process,
                    processes_known: prep.processes.is_some(),
                })
            }
            RowKey::Group(GroupKey::Category(category)) => {
                let group = attribution?
                    .by_category()
                    .iter()
                    .find(|group| group.key == GroupKey::Category(*category))?;
                let first_dir = group.nodes.iter().find_map(|node| match node {
                    NodeRef::Dir(id) => Some(*id),
                    NodeRef::File(_) => None,
                });
                let known: Option<KnownLocation> = group.nodes.iter().find_map(|node| match node {
                    NodeRef::Dir(id) => attribution?.for_dir(*id).known.cloned(),
                    NodeRef::File(id) => attribution?.for_file(*id, tree).known.cloned(),
                });
                Some(Subject::Category {
                    label: row.name.clone(),
                    folder: first_dir.map(|id| path_facts_of_dir(tree, id)),
                    known,
                })
            }
            _ => None,
        }
    }

    // ---- actions ----

    pub(super) fn run_action(&mut self, action: StorageAction, ctx: &mut AppCtx) -> Task<Message> {
        match action {
            StorageAction::Shell(_) => Task::none(),
            StorageAction::Run { target, verb } => {
                self.queue.clear();
                self.open_flow(ctx, target, verb)
            }
            StorageAction::Rescan(id) => self.start_rescan(id, ctx),
            StorageAction::Measure(id) => {
                self.pending = Some(Pending::ConfirmMeasure(id));
                Task::none()
            }
            StorageAction::FilesOfType(ext) => {
                let event = self.explorer.show_files_of_type(ext);
                ctx.set_ui_state(
                    keys::STORAGE_VIEW,
                    View::Files.slug().to_string(),
                    "folders".to_string(),
                );
                self.handle_event(event, ctx)
            }
            StorageAction::CleanUp { title, known } => {
                self.cleanup = Some(CleanupHint::new(title, &known, self.model.env.windows));
                Task::none()
            }
            StorageAction::EndApp { app, processes } => {
                if !processes.is_empty() {
                    self.pending = Some(Pending::EndApp { app, processes });
                }
                Task::none()
            }
            StorageAction::OpenUninstall { package_key, name } => {
                if let Some(record) = self.lookups.record(&package_key) {
                    self.uninstall = Some(UninstallDialog::new(
                        name,
                        UninstallEntry::for_record(record),
                    ));
                }
                Task::none()
            }
        }
    }

    fn open_flow(
        &mut self,
        ctx: &mut AppCtx,
        target: EntityTarget,
        verb: EntityVerb,
    ) -> Task<Message> {
        if self.rescan.is_some() {
            ctx.toast(ToastOptions::info(BUSY));
            return Task::none();
        }
        match self.flow.open(ctx, target, verb) {
            Ok(task) => task.map(Message::Flow),
            Err(busy) => {
                ctx.toast(ToastOptions::info(busy.to_string()));
                Task::none()
            }
        }
    }

    pub(super) fn confirm_measure(&mut self, id: DirId, ctx: &mut AppCtx) -> Task<Message> {
        let Some(path) = self
            .model
            .selected_view()
            .and_then(|view| view.ready())
            .and_then(|ready| ready.tree.utf8_path(id))
        else {
            return Task::none();
        };
        match EntityTarget::from_paths([path.as_str()]) {
            Some(target) => self.open_flow(ctx, target, EntityVerb::MeasureFolder),
            None => Task::none(),
        }
    }

    pub(super) fn confirm_end_app(
        &mut self,
        processes: Vec<EntityTarget>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        self.queue = processes.into();
        self.next_queued(ctx)
    }

    fn next_queued(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        match self.queue.pop_front() {
            Some(target) => {
                let verb = EntityVerb::EndProcess(self.kill_mode());
                self.open_flow(ctx, target, verb)
            }
            None => Task::none(),
        }
    }

    /// The question above the explorer for a pending administrator action or app end.
    pub(super) fn pending_text(&self, pending: &Pending) -> Option<(String, &'static str)> {
        match pending {
            Pending::ConfirmMeasure(id) => {
                let ready = self.model.selected_view()?.ready()?;
                let path = path_facts_of_dir(&ready.tree, *id);
                let plan = EntityTarget::from_paths([path.text.as_deref()?]).map(|target| {
                    self.flow
                        .actions()
                        .plan(&target, &EntityVerb::MeasureFolder)
                })?;
                Some((
                    format!(
                        "Measure {} with administrator rights? {}",
                        path.display,
                        approval_line(plan.approval)
                    ),
                    "Measure",
                ))
            }
            Pending::EndApp { app, processes } => {
                let names: Vec<String> = processes
                    .iter()
                    .map(|target| match target {
                        EntityTarget::Process(process) => {
                            format!("{} ({})", process.name, process.pid)
                        }
                        other => other.label(),
                    })
                    .collect();
                Some((
                    format!("End these programs of {app}? {}", names.join(", ")),
                    "End them",
                ))
            }
            _ => None,
        }
    }

    // ---- outcomes ----

    pub(super) fn on_outcome(&mut self, outcome: FlowOutcome, ctx: &mut AppCtx) -> Task<Message> {
        let FlowOutcome {
            target,
            verb,
            result,
        } = outcome;
        let Ok(job) = result else {
            self.queue.clear();
            return Task::none();
        };
        match (&verb, job) {
            (EntityVerb::MeasureFolder, JobResult::Measured(measured)) => {
                self.apply_measure(&target, &measured)
            }
            (
                EntityVerb::DeletePermanently | EntityVerb::ForceDelete(_),
                JobResult::Deleted(report),
            ) => {
                let failed: Vec<String> = report.failures.iter().map(|f| f.path.clone()).collect();
                self.apply_delete(&target, &failed, ctx)
            }
            (EntityVerb::EndProcess(_), _) => {
                #[cfg(target_os = "linux")]
                let reload = self.reload_deleted_if_loaded();
                #[cfg(not(target_os = "linux"))]
                let reload = Task::none();
                Task::batch([self.next_queued(ctx), reload])
            }
            #[cfg(target_os = "linux")]
            (EntityVerb::RestartService, _) => self.reload_deleted_if_loaded(),
            _ => Task::none(),
        }
    }

    fn apply_measure(
        &mut self,
        target: &EntityTarget,
        measured: &uplink_proto::actions::MeasuredTree,
    ) -> Task<Message> {
        let Some(volume) = self.model.selected.clone() else {
            return Task::none();
        };
        let ignore_case = self.model.env.windows;
        let mode = self.model.size_mode;
        let Some(path) = target.paths().first().map(|p| p.as_str().to_owned()) else {
            return Task::none();
        };
        let Some(NodeRef::Dir(dir)) = self
            .model
            .selected_view()
            .and_then(|view| view.ready())
            .and_then(|ready| explorer::edit::locate(&ready.tree, &path, ignore_case))
        else {
            return Task::none();
        };
        let merged = tree_of(measured, &volume, mode);
        let edited = self.model.tree_edited(&volume, |tree| {
            let _ = tree.replace_subtree(dir, merged);
        });
        match edited {
            Some(tree) => {
                self.explorer.tree_changed(&tree);
                self.explorer.mark_measured(dir);
                self.attribute(volume, tree)
            }
            None => Task::none(),
        }
    }

    fn apply_delete(
        &mut self,
        target: &EntityTarget,
        failed: &[String],
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(volume) = self.model.selected.clone() else {
            return Task::none();
        };
        let ignore_case = self.model.env.windows;
        let paths: Vec<String> = target
            .paths()
            .iter()
            .map(|p| p.as_str().to_owned())
            .collect();
        let mut rescans = Vec::new();
        let edited = self.model.tree_edited(&volume, |tree| {
            rescans = apply_delete(tree, &paths, failed, ignore_case).rescan;
        });
        let mut tasks = vec![self.refresh()];
        if let Some(tree) = edited {
            self.explorer.tree_changed(&tree);
            tasks.push(self.attribute(volume, tree));
        }
        if let Some(dir) = rescans.first().copied() {
            tasks.push(self.start_rescan(dir, ctx));
        }
        Task::batch(tasks)
    }

    // ---- rescan ----

    pub(super) fn start_rescan(&mut self, dir: DirId, ctx: &mut AppCtx) -> Task<Message> {
        if self.rescan.is_some() || self.flow.is_open() {
            ctx.toast(ToastOptions::info(BUSY));
            return Task::none();
        }
        let Some(view) = self.model.selected_view() else {
            return Task::none();
        };
        let Some(ready) = view.ready() else {
            return Task::none();
        };
        if !ready.tree.contains(dir) {
            return Task::none();
        }
        let volume = view.volume.clone();
        let others: Vec<_> = self
            .model
            .volumes
            .iter()
            .filter(|other| other.key() != view.key())
            .map(|other| &other.volume)
            .collect();
        let name = ready.tree.display_name(dir);
        let (run, events) = RescanRun::start((*ready.tree).clone(), dir, &volume, &others);
        self.next_run += 1;
        let run_id = self.next_run;
        self.rescan = Some(ActiveRescan {
            id: run_id,
            dir,
            volume: volume.id.0.clone(),
            name,
            detail: String::new(),
            _run: run,
        });
        Task::run(events, move |event| Message::Rescan { run: run_id, event })
    }

    pub(super) fn on_rescan(
        &mut self,
        run: u64,
        event: RescanEvent,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(active) = self.rescan.as_mut().filter(|active| active.id == run) else {
            return Task::none();
        };
        match event {
            RescanEvent::Progress(progress) => {
                if self.visible {
                    active.detail = format!(
                        "{} items, {}",
                        progress.entries,
                        format_size(Some(progress.bytes_alloc))
                    );
                }
                Task::none()
            }
            RescanEvent::Done(end) => {
                let (dir, volume) = (active.dir, active.volume.clone());
                self.rescan = None;
                match &*end {
                    RescanEnd::Scanned { tree, .. } => {
                        let fast = self
                            .model
                            .get(&volume)
                            .and_then(|view| view.ready())
                            .is_some_and(|ready| ready.report.source == ScanSource::NtfsMft);
                        if !self.model.tree_replaced(&volume, tree.clone()) {
                            return Task::none();
                        }
                        self.explorer.tree_changed(tree);
                        if fast {
                            self.explorer.mark_rescanned(dir);
                        }
                        Task::batch([self.attribute(volume, tree.clone()), self.refresh()])
                    }
                    RescanEnd::Cancelled => Task::none(),
                    RescanEnd::Failed(reason) => {
                        ctx.toast(ToastOptions::warning(format!(
                            "The rescan did not finish. {reason}"
                        )));
                        Task::none()
                    }
                }
            }
        }
    }
}

/// The program file of an app's uninstaller (Windows registry apps) or its AppImage file.
fn uninstaller_program(record: &PackageRecord) -> Option<String> {
    match UninstallEntry::for_record(record) {
        UninstallEntry::Run(command) => Some(command.program),
        _ if record.source == uplink_proto::installs::PackageSourceKind::AppImage => {
            record.install_location.clone()
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
impl State {
    pub(super) fn deleted_panel(
        &self,
        p: crate::theme::Palette,
    ) -> Option<iced::Element<'_, Message>> {
        let selected = self.model.selected.as_deref()?;
        let ready = self.model.selected_view()?.ready().is_some();
        let loaded = !matches!(self.deleted, deleted_open::Load::Idle);
        if !ready && !loaded {
            return None;
        }
        let busy = matches!(self.deleted, deleted_open::Load::Loading)
            || self.flow.is_open()
            || self.rescan.is_some();
        Some(deleted_open::panel(&self.deleted, selected, busy, p).map(Message::DeletedOpen))
    }

    pub(super) fn on_deleted_open(
        &mut self,
        message: deleted_open::Message,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            deleted_open::Message::Check => self.load_deleted(false),
            deleted_open::Message::Everyone => self.load_deleted(true),
            deleted_open::Message::Act(held) => {
                let (target, verb) = match held.action {
                    deleted_open::HolderAction::RestartService { unit } => (
                        EntityTarget::Service {
                            display_name: unit.clone(),
                            name: unit,
                        },
                        EntityVerb::RestartService,
                    ),
                    deleted_open::HolderAction::EndProgram => (
                        EntityTarget::Process(held.holder),
                        EntityVerb::EndProcess(KillMode::Graceful),
                    ),
                    deleted_open::HolderAction::Blocked { .. } => return Task::none(),
                };
                self.queue.clear();
                self.open_flow(ctx, target, verb)
            }
        }
    }

    pub(super) fn load_deleted(&mut self, everyone: bool) -> Task<Message> {
        self.deleted = deleted_open::Load::Loading;
        let host = self.host.clone();
        Task::perform(
            async move {
                if everyone {
                    deleted_open::fetch_everyone(host).await
                } else {
                    tokio::task::spawn_blocking(deleted_open::fetch_own)
                        .await
                        .unwrap_or_else(|error| Err(error.to_string()))
                }
            },
            move |result| Message::DeletedLoaded { everyone, result },
        )
    }

    pub(super) fn on_deleted_loaded(
        &mut self,
        everyone: bool,
        result: Result<deleted_open::Request, String>,
    ) {
        self.deleted = match result {
            Err(reason) => deleted_open::Load::Failed(reason),
            Ok(request) => {
                let volumes: Vec<_> = self
                    .model
                    .volumes
                    .iter()
                    .map(|view| view.volume.clone())
                    .collect();
                let actions = self.flow.actions();
                let held = deleted_open::Held::build(
                    &request.files,
                    &volumes,
                    |pid| request.units.get(&pid).cloned(),
                    |holder| {
                        actions.plan(
                            &EntityTarget::Process(holder.clone()),
                            &EntityVerb::EndProcess(KillMode::Graceful),
                        )
                    },
                );
                deleted_open::Load::Loaded {
                    held,
                    everyone,
                    checked_ms: crate::kit::last_updated::now_ms(),
                }
            }
        };
    }
}

#[cfg(target_os = "linux")]
impl State {
    fn reload_deleted_if_loaded(&mut self) -> Task<Message> {
        match &self.deleted {
            deleted_open::Load::Loaded { everyone, .. } => {
                let everyone = *everyone;
                Task::batch([self.load_deleted(everyone), self.refresh()])
            }
            _ => Task::none(),
        }
    }
}
