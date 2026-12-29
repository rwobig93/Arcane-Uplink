//! Storage tab: the volume overview, scan lifecycle and saved scans, with
//! attribution of disk space to apps, services and well-known locations.
//!
//! Scans run in this process as the signed-in user (or through the NTFS fast
//! scan with an administrator prompt), so the tab works without the agent.
//! Nothing runs while the tab is hidden and no scan is active.

pub mod attribution;
pub mod cache;
pub mod cleanup_hint;
pub mod deleted_open;
#[cfg(debug_assertions)]
pub mod demo_source;
pub mod explorer;
pub mod fast_scan;
pub mod menu;
pub mod model;
mod row_menu;
pub mod runner;
mod volumes;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::event::{self, Event, Status as EventStatus};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_core::flatpak::Flatpak;
use uplink_osops::attribution::{KnownLocations, PackageOwners, ServiceLocations};
use uplink_osops::scan::{DirId, ScanTree, SizeMode};
use uplink_osops::volumes::{VolumeList, DEFAULT_PROBE_TIMEOUT};
use uplink_proto::installs::PackageRecord;

use self::attribution::{Attribution, Attributor};
use self::cache::{CacheLoad, CacheSave, StorageCache, CORRUPT_TOAST};
use self::cleanup_hint::CleanupHint;
use self::explorer::rescan::RescanEvent;
use self::explorer::{Explorer, RowKey, View};
use self::menu::StorageAction;
use self::model::{
    banners, BannerTone, Remedy, ScanDecision, ScanEnv, ScanPlan, ScanSlot, StorageModel,
    VolumeView,
};
use self::row_menu::{ActiveRescan, Lookups, MenuPrep};
use self::runner::{RunEnd, RunEvent, ScanRun};
use crate::config::keys;
use crate::entity::{EntityActionFlow, EntityActions, EntityFacts, EntityTarget, FlowMessage};
use crate::features::installs::client::InstallsClient;
use crate::format::units::format_size;
use crate::kit::bar::BarState;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, chip, small_button};
use crate::kit::last_updated::now_ms;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Panel;
use crate::kit::table::TableKey;
use crate::kit::toast::ToastOptions;
use crate::kit::uninstall_dialog::{UninstallAction, UninstallDialog, UninstallMessage};
use crate::motion::{Animate, MotionClock};
use crate::platform::uninstall::UninstallError;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::{ButtonKind, Palette};

/// How often the volume list is read again while the tab is on screen.
const REFRESH: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub enum Message {
    Refresh,
    Listed {
        generation: u64,
        result: Result<VolumeList, String>,
    },
    CacheLoaded {
        volume: String,
        load: Arc<CacheLoad>,
    },
    Open(String),
    Scan(String),
    Cancel(String),
    SetFastScan(bool),
    SetSizeMode(SizeMode),
    /// Rescan with the fast scan switched on (the unreadable-folders remedy).
    RemedyFastScan(String),
    ConfirmNetwork,
    StopAndScan,
    DismissPending,
    Run {
        run: u64,
        event: RunEvent,
    },
    Attributed {
        volume: String,
        tree: Arc<ScanTree>,
        attribution: Arc<Attribution>,
        lookups: Arc<Lookups>,
    },
    Saved {
        volume: String,
        tree: Arc<ScanTree>,
        result: CacheSave,
    },
    /// Escape was pressed.
    Dismiss,
    Explorer(explorer::Message),
    /// A choice in a row menu.
    Menu(StorageAction),
    /// What a row menu needed has been read.
    Prepared {
        key: RowKey,
        trigger: crate::kit::context_area::ContextTrigger,
        prep: Arc<MenuPrep>,
    },
    Rescan {
        run: u64,
        event: RescanEvent,
    },
    Flow(FlowMessage),
    FlowEscape,
    Facts(Box<EntityFacts>),
    ConfirmMeasure,
    ConfirmEndApp,
    Cleanup(cleanup_hint::Message),
    Uninstall(UninstallMessage),
    UninstallLaunched(Result<(), UninstallError>),
    #[cfg(target_os = "linux")]
    DeletedOpen(deleted_open::Message),
    #[cfg(target_os = "linux")]
    DeletedLoaded {
        everyone: bool,
        result: Result<deleted_open::Request, String>,
    },
    Noop,
}

/// A question waiting for the user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// Stop `running` to scan `wanted` instead.
    StopRunning {
        running: String,
        wanted: String,
    },
    ConfirmNetwork(String),
    /// Measure an unreadable folder with administrator rights.
    ConfirmMeasure(DirId),
    EndApp {
        app: String,
        processes: Vec<EntityTarget>,
    },
}

struct ActiveRun {
    id: u64,
    volume: String,
    run: ScanRun,
}

pub struct State {
    /// Inside a Flatpak a scan would list the sandbox's files, and deleting one through the
    /// service would delete the computer's file at the same path, so nothing is scanned.
    sandboxed: bool,
    model: StorageModel,
    bars: HashMap<String, BarState>,
    cache: Option<StorageCache>,
    /// Scan the open volume once, when the first drive list arrives.
    autoscan: bool,
    host: Arc<uplink_host::ipc::HostHandle>,
    visible: bool,
    generation: u64,
    listing: bool,
    pruned: bool,
    run: Option<ActiveRun>,
    next_run: u64,
    pending: Option<Pending>,
    /// A scan to start as soon as the one being stopped has ended.
    queued: Option<String>,
    explorer: Explorer,
    flow: EntityActionFlow,
    lookups: Arc<Lookups>,
    rescan: Option<ActiveRescan>,
    uninstall: Option<UninstallDialog>,
    cleanup: Option<CleanupHint>,
    /// Processes still to end after the one being confirmed.
    queue: VecDeque<EntityTarget>,
    #[cfg(target_os = "linux")]
    deleted: deleted_open::Load,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("visible", &self.visible)
            .field("volumes", &self.model.volumes.len())
            .field("scanning", &self.run.is_some())
            .finish_non_exhaustive()
    }
}

impl State {
    /// A question, an action such as a delete, or an uninstall dialog is open.
    pub fn blocks_restart(&self) -> bool {
        self.flow.is_open()
            || self.pending.is_some()
            || !self.queue.is_empty()
            || self.uninstall.is_some()
    }

    pub fn new(ctx: &AppCtx) -> Self {
        let env = ScanEnv::current();
        let size_mode = ctx
            .ui
            .ui_state_or(keys::STORAGE_SIZE_MODE, SizeMode::Allocated);
        let fast_scan = ctx
            .ui
            .ui_state_bool(keys::STORAGE_FAST_SCAN, env.fast_scan_default());
        let selected = ctx.ui.ui_state::<String>(keys::STORAGE_SELECTED_VOLUME);
        let view = ctx
            .ui
            .ui_state::<String>(keys::STORAGE_VIEW)
            .and_then(|slug| View::from_slug(&slug))
            .unwrap_or(View::Folders);
        Self {
            sandboxed: Flatpak::is_active(),
            model: StorageModel::new(env, size_mode, fast_scan, selected),
            bars: HashMap::new(),
            cache: if uses_demo_source() {
                None
            } else {
                StorageCache::for_current_user()
            },
            autoscan: ctx.ui.ui_state_bool(keys::STORAGE_AUTOSCAN, false),
            host: ctx.host.clone(),
            visible: false,
            generation: 0,
            listing: false,
            pruned: false,
            run: None,
            next_run: 0,
            pending: None,
            queued: None,
            explorer: Explorer::new(view),
            flow: EntityActionFlow::new(EntityActions::new(ctx.host.clone())),
            lookups: Arc::new(Lookups::default()),
            rescan: None,
            uninstall: None,
            cleanup: None,
            queue: VecDeque::new(),
            #[cfg(target_os = "linux")]
            deleted: deleted_open::Load::default(),
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        let task = self.dispatch(message, ctx);
        let sync = self.sync_explorer(ctx);
        Task::batch([task, sync])
    }

    fn dispatch(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Refresh => self.refresh(),
            Message::Listed { generation, result } => self.on_listed(generation, result, ctx),
            Message::CacheLoaded { volume, load } => self.on_cache_loaded(&volume, &load, ctx),
            Message::Open(id) => {
                if self.model.get(&id).is_some() && self.model.selected.as_deref() != Some(&id) {
                    ctx.set_ui_state(keys::STORAGE_SELECTED_VOLUME, Some(id.clone()), None);
                    self.model.selected = Some(id);
                }
                Task::none()
            }
            Message::Scan(id) => self.request_scan(&id),
            Message::Cancel(id) => {
                self.cancel(&id);
                Task::none()
            }
            Message::SetFastScan(on) => {
                self.set_fast_scan(on, ctx);
                Task::none()
            }
            Message::SetSizeMode(mode) => {
                ctx.set_ui_state(keys::STORAGE_SIZE_MODE, mode, SizeMode::Allocated);
                self.model.size_mode = mode;
                Task::none()
            }
            Message::RemedyFastScan(id) => {
                self.set_fast_scan(true, ctx);
                self.request_scan(&id)
            }
            Message::ConfirmNetwork => match self.pending.take() {
                Some(Pending::ConfirmNetwork(id)) => {
                    self.model.confirm_network(&id);
                    self.request_scan(&id)
                }
                other => {
                    self.pending = other;
                    Task::none()
                }
            },
            Message::StopAndScan => {
                if let Some(Pending::StopRunning { running, wanted }) = self.pending.take() {
                    self.queued = Some(wanted);
                    self.cancel(&running);
                }
                Task::none()
            }
            Message::DismissPending => {
                self.pending = None;
                Task::none()
            }
            Message::Dismiss => {
                if self.pending.take().is_none() {
                    let _ = self.explorer.clear_filters();
                }
                Task::none()
            }
            Message::Run { run, event } => self.on_run(run, event, ctx),
            Message::Attributed {
                volume,
                tree,
                attribution,
                lookups,
            } => {
                if self.model.attributed(&volume, &tree, attribution) {
                    self.lookups = lookups;
                    self.explorer.attribution_changed();
                }
                Task::none()
            }
            Message::Explorer(message) => {
                let event = self.explorer.update(message);
                self.handle_event(event, ctx)
            }
            Message::Menu(action) => self.run_action(action, ctx),
            Message::Prepared { key, trigger, prep } => {
                self.on_prepared(&key, trigger, &prep, ctx);
                Task::none()
            }
            Message::Rescan { run, event } => self.on_rescan(run, event, ctx),
            Message::Flow(message) => {
                let (task, outcome) = self.flow.update(message, ctx);
                let follow = match outcome {
                    Some(outcome) => self.on_outcome(outcome, ctx),
                    None => Task::none(),
                };
                Task::batch([task.map(Message::Flow), follow])
            }
            Message::FlowEscape => match self.flow.escape() {
                Some(message) => self.dispatch(Message::Flow(message), ctx),
                None => Task::none(),
            },
            Message::Facts(facts) => {
                self.flow.actions_mut().apply(*facts);
                Task::none()
            }
            Message::ConfirmMeasure => match self.pending.take() {
                Some(Pending::ConfirmMeasure(id)) => self.confirm_measure(id, ctx),
                other => {
                    self.pending = other;
                    Task::none()
                }
            },
            Message::ConfirmEndApp => match self.pending.take() {
                Some(Pending::EndApp { processes, .. }) => self.confirm_end_app(processes, ctx),
                other => {
                    self.pending = other;
                    Task::none()
                }
            },
            Message::Cleanup(message) => {
                match message {
                    cleanup_hint::Message::Close => self.cleanup = None,
                    other => {
                        if let Some(copied) =
                            self.cleanup.as_mut().and_then(|hint| hint.update(other))
                        {
                            ctx.toast(copied.toast());
                            return copied.write();
                        }
                    }
                }
                Task::none()
            }
            Message::Uninstall(message) => self.update_uninstall(message, ctx),
            #[cfg(target_os = "linux")]
            Message::DeletedOpen(message) => self.on_deleted_open(message, ctx),
            #[cfg(target_os = "linux")]
            Message::DeletedLoaded { everyone, result } => {
                self.on_deleted_loaded(everyone, result);
                Task::none()
            }
            Message::UninstallLaunched(result) => {
                match result {
                    Ok(()) => self.uninstall = None,
                    Err(error) => {
                        if let Some(dialog) = self.uninstall.as_mut() {
                            dialog.failed(error.to_string());
                        }
                    }
                }
                Task::none()
            }
            Message::Saved {
                volume,
                tree,
                result,
            } => {
                if let CacheSave::NotSaved(note) = result {
                    self.model.save_note(&volume, &tree, note);
                }
                Task::none()
            }
            Message::Noop => Task::none(),
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        if self.sandboxed {
            return EmptyState::new("Storage is not available in the Flatpak app")
                .description(
                    "The Flatpak app can only see its own files. To see what uses disk space, \
                     install the Arcane Uplink deb or rpm package, or use the AppImage.",
                )
                .view(p);
        }
        let mut page = column![volumes::view(
            &self.model,
            &self.bars,
            p,
            ctx.clock,
            now_ms()
        )]
        .spacing(12)
        .width(Length::Fill);
        if let Some(pending) = self.pending_view(p) {
            page = page.push(pending);
        }
        #[cfg(target_os = "linux")]
        if let Some(panel) = self.deleted_panel(p) {
            page = page.push(panel);
        }
        if let Some(view) = self.model.selected_view() {
            page = page.push(self.detail(view, p));
        }
        crate::kit::scroll::ScrollPage::new(page).view(p)
    }

    /// The open dialogs, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        let p = ctx.palette;
        let cleanup = self.cleanup.as_ref().map(|hint| {
            Modal::new(
                modal::blank(),
                hint.body(p).map(Message::Cleanup),
                Message::Cleanup(cleanup_hint::Message::Close),
            )
            .title(hint.title().to_owned())
            .footer(hint.footer(p).map(Message::Cleanup))
            .size(ModalSize::Standard)
            .view(p)
        });
        let uninstall = self.uninstall.as_ref().map(|dialog| {
            Modal::new(
                modal::blank(),
                dialog.body(p).map(Message::Uninstall),
                Message::Uninstall(UninstallMessage::Close),
            )
            .title(dialog.title())
            .footer(dialog.footer(p).map(Message::Uninstall))
            .size(ModalSize::Standard)
            .view(p)
        });
        let action = self.flow.view(ctx).map(|flow| flow.map(Message::Flow));
        modal::layers([cleanup, uninstall, action])
    }

    fn update_uninstall(&mut self, message: UninstallMessage, ctx: &mut AppCtx) -> Task<Message> {
        let Some(dialog) = self.uninstall.as_mut() else {
            return Task::none();
        };
        match dialog.update(message) {
            UninstallAction::None => Task::none(),
            UninstallAction::Close => {
                self.uninstall = None;
                Task::none()
            }
            UninstallAction::Copied(copied) => {
                ctx.toast(copied.toast());
                copied.write()
            }
            UninstallAction::Launch(entry) => Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || entry.launch())
                        .await
                        .unwrap_or_else(|error| Err(UninstallError::Launch(error.to_string())))
                },
                Message::UninstallLaunched,
            ),
        }
    }

    /// Tells the tab whether it is on screen; showing it reads the drives again.
    pub fn set_visible(&mut self, visible: bool) -> Task<Message> {
        if self.visible == visible {
            return Task::none();
        }
        self.visible = visible;
        if visible {
            Task::batch([
                self.refresh(),
                self.flow.actions().refresh().map(Message::Facts),
            ])
        } else {
            self.pending = None;
            Task::none()
        }
    }

    /// Whether any subscription is needed: only while on screen.
    pub fn wants_subscription(&self) -> bool {
        self.visible
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if !self.wants_subscription() {
            return Subscription::none();
        }
        let mut subscriptions = vec![iced::time::every(REFRESH).map(|_| Message::Refresh)];
        subscriptions.push(if self.flow.is_open() {
            event::listen_with(flow_escape)
        } else {
            event::listen_with(key_message)
        });
        Subscription::batch(subscriptions)
    }

    /// Only the usage bars ease.
    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.visible
            && (self.bars.values().any(|bar| bar.is_animating(clock))
                || self.flow.wants_frames(clock))
    }

    fn refresh(&mut self) -> Task<Message> {
        if self.listing {
            return Task::none();
        }
        self.listing = true;
        self.generation += 1;
        let generation = self.generation;
        Task::perform(
            async {
                tokio::task::spawn_blocking(list_volumes)
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()))
            },
            move |result| Message::Listed { generation, result },
        )
    }

    fn on_listed(
        &mut self,
        generation: u64,
        result: Result<VolumeList, String>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        if generation != self.generation {
            return Task::none();
        }
        self.listing = false;
        let list = match result {
            Ok(list) => list,
            Err(reason) => {
                self.model.list_failed(reason);
                return Task::none();
            }
        };
        let present: Vec<String> = list.volumes.iter().map(|v| v.id.0.clone()).collect();
        let added = self.model.set_volumes(list);
        self.sync_bars(ctx);
        let mut tasks = Vec::new();
        for id in added {
            match &self.cache {
                Some(cache) => tasks.push(load_saved(cache.clone(), id)),
                None => self.model.cache_empty(&id),
            }
        }
        if let (Some(cache), false) = (&self.cache, self.pruned) {
            self.pruned = true;
            let cache = cache.clone();
            tasks.push(Task::perform(
                async move {
                    let _ = tokio::task::spawn_blocking(move || cache.prune(&present)).await;
                },
                |()| Message::Noop,
            ));
        }
        if std::mem::take(&mut self.autoscan) {
            if let Some(id) = self.model.selected.clone() {
                tasks.push(self.request_scan(&id));
            }
        }
        Task::batch(tasks)
    }

    /// Eases each bar to its volume's used share.
    fn sync_bars(&mut self, ctx: &AppCtx) {
        for view in &self.model.volumes {
            let (fraction, tone) = (view.used_fraction(), view.bar_tone());
            match self.bars.get_mut(view.key()) {
                Some(bar) => bar.set(fraction, tone, &ctx.clock),
                None => {
                    self.bars
                        .insert(view.key().to_string(), BarState::new(fraction, tone));
                }
            }
        }
        self.bars
            .retain(|id, _| self.model.volumes.iter().any(|view| view.key() == id));
    }

    fn on_cache_loaded(
        &mut self,
        volume: &str,
        load: &CacheLoad,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match load {
            CacheLoad::Loaded(scan) => {
                let tree = Arc::new(scan.tree.clone());
                self.model.cache_loaded(
                    volume,
                    tree.clone(),
                    scan.report.clone(),
                    scan.header.scanned_at_ms,
                );
                self.attribute(volume.to_string(), tree)
            }
            CacheLoad::Corrupt => {
                ctx.toast(ToastOptions::warning(CORRUPT_TOAST));
                self.model.cache_empty(volume);
                Task::none()
            }
            CacheLoad::Failed(reason) => {
                tracing::warn!(%reason, "saved storage scan not read");
                self.model.cache_empty(volume);
                Task::none()
            }
            CacheLoad::Missing | CacheLoad::Elevated => {
                self.model.cache_empty(volume);
                Task::none()
            }
        }
    }

    fn set_fast_scan(&mut self, on: bool, ctx: &mut AppCtx) {
        ctx.set_ui_state(
            keys::STORAGE_FAST_SCAN,
            on,
            self.model.env.fast_scan_default(),
        );
        self.model.fast_scan = on;
    }

    fn request_scan(&mut self, id: &str) -> Task<Message> {
        if self.sandboxed {
            return Task::none();
        }
        match self.model.request_scan(id) {
            ScanDecision::Start(plan) => {
                self.pending = None;
                self.start(id, plan)
            }
            ScanDecision::ConfirmNetwork => {
                self.pending = Some(Pending::ConfirmNetwork(id.to_string()));
                Task::none()
            }
            ScanDecision::AskStopRunning(running) => {
                self.pending = Some(Pending::StopRunning {
                    running,
                    wanted: id.to_string(),
                });
                Task::none()
            }
            // The row already says why (not connected, not responding).
            ScanDecision::Unavailable(_) | ScanDecision::Unknown => Task::none(),
        }
    }

    fn start(&mut self, id: &str, plan: ScanPlan) -> Task<Message> {
        self.rescan = None;
        self.model.begin(id, &plan, Instant::now());
        self.launch(id, Some(plan))
    }

    /// Starts the scan thread for a volume already marked as scanning; `None`
    /// runs the walker.
    fn launch(&mut self, id: &str, plan: Option<ScanPlan>) -> Task<Message> {
        let Some(view) = self.model.get(id) else {
            return Task::none();
        };
        let volume = view.volume.clone();
        let others: Vec<_> = self
            .model
            .volumes
            .iter()
            .filter(|other| other.key() != id)
            .map(|other| &other.volume)
            .collect();
        let size_mode = self.model.size_mode;
        let (run, events) = match plan {
            Some(ScanPlan::Fast(eligibility)) => {
                ScanRun::fast(&volume, &others, eligibility, size_mode)
            }
            _ => ScanRun::walker(&volume, &others, size_mode),
        };
        self.next_run += 1;
        let run_id = self.next_run;
        self.run = Some(ActiveRun {
            id: run_id,
            volume: id.to_string(),
            run,
        });
        Task::run(events, move |event| Message::Run { run: run_id, event })
    }

    fn cancel(&self, id: &str) {
        if let Some(active) = self.run.as_ref().filter(|active| active.volume == id) {
            active.run.cancel();
        }
    }

    fn on_run(&mut self, run: u64, event: RunEvent, ctx: &mut AppCtx) -> Task<Message> {
        let Some(active) = self.run.as_ref().filter(|active| active.id == run) else {
            return Task::none();
        };
        let volume = active.volume.clone();
        match event {
            RunEvent::AwaitingApproval => Task::none(),
            RunEvent::Progress(progress) => {
                // Scanning goes on while the tab is hidden, but nothing is drawn for it.
                if self.visible {
                    self.model.progress(&volume, progress, Instant::now());
                }
                Task::none()
            }
            RunEvent::Done(end) => {
                self.run = None;
                let task = self.on_end(&volume, &end, ctx);
                let queued = self.queued.take().map(|id| self.request_scan(&id));
                Task::batch([task, queued.unwrap_or_else(Task::none)])
            }
        }
    }

    fn on_end(&mut self, volume: &str, end: &RunEnd, _ctx: &mut AppCtx) -> Task<Message> {
        match end {
            RunEnd::Scanned { tree, report } => {
                let save = self
                    .model
                    .finished(volume, tree.clone(), report.clone(), now_ms());
                let mut tasks = vec![self.attribute(volume.to_string(), tree.clone())];
                if let (true, Some(cache)) = (save, &self.cache) {
                    tasks.push(save_scan(
                        cache.clone(),
                        volume.to_string(),
                        tree.clone(),
                        report.clone(),
                    ));
                }
                Task::batch(tasks)
            }
            RunEnd::Fallback(reason) => {
                if self
                    .model
                    .fall_back(volume, reason.message(), Instant::now())
                {
                    self.launch(volume, None)
                } else {
                    self.model.failed(volume, reason.message());
                    Task::none()
                }
            }
            RunEnd::Cancelled => {
                self.model.cancelled(volume);
                Task::none()
            }
            RunEnd::Failed(reason) => {
                self.model.failed(volume, reason.clone());
                Task::none()
            }
        }
    }

    /// Joins the scan with installed apps, services and known locations.
    fn attribute(&self, volume: String, tree: Arc<ScanTree>) -> Task<Message> {
        let client = InstallsClient::new(self.host.clone());
        Task::perform(
            async move {
                let inventory = client.inventory().await.unwrap_or_default();
                let joined = tree.clone();
                let attribution =
                    tokio::task::spawn_blocking(move || join(&joined, inventory)).await;
                (volume, tree, attribution.ok())
            },
            |(volume, tree, attribution)| match attribution {
                Some((attribution, lookups)) => Message::Attributed {
                    volume,
                    tree,
                    attribution: Arc::new(attribution),
                    lookups: Arc::new(lookups),
                },
                None => Message::Noop,
            },
        )
    }

    fn pending_view<'a>(&'a self, p: Palette) -> Option<Element<'a, Message>> {
        let (question, yes, yes_message, no) = match self.pending.as_ref()? {
            Pending::StopRunning { running, wanted } => (
                format!(
                    "{} is still being scanned. Stop that scan to scan {}?",
                    self.title_of(running),
                    self.title_of(wanted)
                ),
                "Stop and scan",
                Message::StopAndScan,
                "Keep scanning",
            ),
            Pending::ConfirmNetwork(id) => (
                format!(
                    "{} - {}. Scan it anyway?",
                    self.title_of(id),
                    model::NETWORK_WARNING
                ),
                "Scan",
                Message::ConfirmNetwork,
                "Cancel",
            ),
            pending @ Pending::ConfirmMeasure(_) => {
                let (question, yes) = self.pending_text(pending)?;
                (question, yes, Message::ConfirmMeasure, "Cancel")
            }
            pending @ Pending::EndApp { .. } => {
                let (question, yes) = self.pending_text(pending)?;
                (question, yes, Message::ConfirmEndApp, "Cancel")
            }
        };
        let content = row![
            text(question).size(13).color(p.text).width(Length::Fill),
            small_button(p, yes, ButtonKind::Primary, Some(yes_message)),
            small_button(p, no, ButtonKind::Ghost, Some(Message::DismissPending)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        Some(Panel::new(content).padding(10).view(p))
    }

    fn title_of(&self, id: &str) -> String {
        self.model
            .get(id)
            .map_or_else(|| id.to_string(), VolumeView::title)
    }

    /// The open volume: its scan state, or the result with its notices.
    fn detail<'a>(&'a self, view: &'a VolumeView, p: Palette) -> Element<'a, Message> {
        let id = view.key().to_string();
        let title = view.title();
        match &view.slot {
            ScanSlot::Loading => EmptyState::new("Reading the saved scan...").view(p),
            ScanSlot::Idle => EmptyState::new(format!("Scan {title} to see what uses its space"))
                .action_button("Scan", ButtonKind::Primary, Message::Scan(id))
                .view(p),
            ScanSlot::AwaitingApproval => EmptyState::new("Waiting for Windows approval")
                .description(
                    "Approve the prompt to read the drive's file table. \
                     Declining it scans the drive normally.",
                )
                .view(p),
            ScanSlot::Scanning {
                progress,
                started,
                fallback,
                ..
            } => {
                let mut lines = Vec::new();
                if let Some(reason) = fallback {
                    lines.push(model::fallback_note(reason));
                }
                if let Some(progress) = progress {
                    lines.push(format!(
                        "{} items found, {} so far in {}",
                        progress.entries,
                        format_size(Some(progress.bytes_alloc)),
                        elapsed_label(started.elapsed()),
                    ));
                    if !progress.current_dir.is_empty() {
                        lines.push(
                            crate::format::truncate_chars(&progress.current_dir, 90).into_owned(),
                        );
                    }
                }
                EmptyState::new(view.scan_label(now_ms()))
                    .description(lines.join("\n"))
                    .action_button("Cancel", ButtonKind::Ghost, Message::Cancel(id))
                    .view(p)
            }
            ScanSlot::Cancelled => EmptyState::new("Scan cancelled")
                .action_button("Scan again", ButtonKind::Primary, Message::Scan(id))
                .view(p),
            ScanSlot::Failed { reason } => EmptyState::new("The scan did not finish")
                .description(reason.as_str())
                .action_button("Retry", ButtonKind::Primary, Message::Scan(id))
                .view(p),
            ScanSlot::Ready(ready) => column![
                self.result(view, ready, p),
                self.explorer.view(p, &self.explorer_info())
            ]
            .spacing(12)
            .into(),
        }
    }

    fn result<'a>(
        &'a self,
        view: &'a VolumeView,
        ready: &'a model::ReadyScan,
        p: Palette,
    ) -> Element<'a, Message> {
        let id = view.key().to_string();
        let totals = ready.totals;
        let (mode_label, scanned) = match self.model.size_mode {
            SizeMode::Allocated => ("Size on disk", totals.alloc),
            SizeMode::Logical => ("Size", totals.logical),
        };
        let modes = row![
            chip(
                p,
                "Size on disk",
                self.model.size_mode == SizeMode::Allocated,
                Message::SetSizeMode(SizeMode::Allocated),
            ),
            chip(
                p,
                "Size",
                self.model.size_mode == SizeMode::Logical,
                Message::SetSizeMode(SizeMode::Logical),
            ),
        ]
        .spacing(4);
        let header = row![
            text(format!(
                "{mode_label}: {} in {} files and {} folders",
                format_size(Some(scanned)),
                totals.files,
                totals.dirs
            ))
            .size(14)
            .color(p.text),
            space().width(Length::Fill),
            modes,
            action_button(
                p,
                "Rescan",
                ButtonKind::Ghost,
                Some(Message::Scan(id.clone()))
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let mut content = column![header].spacing(10);
        for banner in banners(view, ready, &self.model.env) {
            let color = match banner.tone {
                BannerTone::Info => p.text_secondary,
                BannerTone::Warning => p.warning,
            };
            let mut line = row![text(banner.text).size(12).color(color)]
                .spacing(10)
                .align_y(Alignment::Center);
            if let Some(remedy) = banner.remedy {
                let message = match remedy {
                    Remedy::FastScan => Some(Message::RemedyFastScan(id.clone())),
                    // Each unreadable folder is measured from the explorer.
                    Remedy::MeasureFolders => None,
                };
                if message.is_some() {
                    line = line.push(small_button(p, remedy.label(), ButtonKind::Ghost, message));
                } else {
                    line = line.push(text(remedy.label()).size(12).color(p.text_muted));
                }
            }
            content = content.push(line);
        }
        Panel::new(container(content).width(Length::Fill))
            .title(format!("What uses the space on {}", view.title()))
            .view(p)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // Leaving the app ends the scan; the thread stops within its poll interval.
        if let Some(active) = &self.run {
            active.run.cancel();
        }
    }
}

fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

fn key_message(event: Event, status: EventStatus, _window: iced::window::Id) -> Option<Message> {
    let Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) = event else {
        return None;
    };
    if status != EventStatus::Ignored {
        return None;
    }
    match key {
        Key::Named(Named::Escape) => Some(Message::Dismiss),
        Key::Named(Named::ArrowLeft) => Some(Message::Explorer(explorer::Message::Fold(false))),
        Key::Named(Named::ArrowRight) => Some(Message::Explorer(explorer::Message::Fold(true))),
        other => {
            TableKey::from_key(&other).map(|key| Message::Explorer(explorer::Message::Key(key)))
        }
    }
}

fn flow_escape(event: Event, status: EventStatus, _window: iced::window::Id) -> Option<Message> {
    crate::kit::modal::escape_pressed(&event, status).then_some(Message::FlowEscape)
}

/// Whether the debug-only folder source replaces the machine's drives; its
/// scans are not saved and the saved scans of real drives are left alone.
#[cfg(debug_assertions)]
fn uses_demo_source() -> bool {
    demo_source::DemoSource::current().is_some()
}

#[cfg(not(debug_assertions))]
fn uses_demo_source() -> bool {
    false
}

fn list_volumes() -> Result<VolumeList, String> {
    #[cfg(debug_assertions)]
    if let Some(source) = demo_source::DemoSource::current() {
        return Ok(source.list());
    }
    list_system_volumes()
}

#[cfg(any(windows, target_os = "linux"))]
fn list_system_volumes() -> Result<VolumeList, String> {
    Ok(uplink_osops::volumes::Volumes::shared().list(DEFAULT_PROBE_TIMEOUT))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn list_system_volumes() -> Result<VolumeList, String> {
    let _ = DEFAULT_PROBE_TIMEOUT;
    Err("Drives are not listed on this system".into())
}

fn load_saved(cache: StorageCache, volume: String) -> Task<Message> {
    Task::perform(
        async move {
            let id = volume.clone();
            let load = tokio::task::spawn_blocking(move || cache.load(&id))
                .await
                .unwrap_or_else(|error| CacheLoad::Failed(error.to_string()));
            (volume, load)
        },
        |(volume, load)| Message::CacheLoaded {
            volume,
            load: Arc::new(load),
        },
    )
}

fn save_scan(
    cache: StorageCache,
    volume: String,
    tree: Arc<ScanTree>,
    report: uplink_osops::scan::ScanReport,
) -> Task<Message> {
    Task::perform(
        async move {
            let (id, saved) = (volume.clone(), tree.clone());
            let result =
                tokio::task::spawn_blocking(move || cache.save(&id, &saved, &report)).await;
            (volume, tree, result)
        },
        |(volume, tree, result)| match result {
            Ok(result) => Message::Saved {
                volume,
                tree,
                result,
            },
            Err(_) => Message::Noop,
        },
    )
}

/// Blocking: the installed-app, service and known-location join for one tree.
fn join(tree: &ScanTree, inventory: Vec<PackageRecord>) -> (Attribution, Lookups) {
    let attributor = Attributor::current();
    let services = ServiceLocations::load();
    let known = KnownLocations::for_current_user();
    let queries = attributor.owner_queries(tree);
    let owners = if queries.is_empty() {
        HashMap::new()
    } else {
        PackageOwners::system().lookup(&queries).owners
    };
    let attribution = attributor.build(tree, &inventory, &services.services, &known, &owners);
    (
        attribution,
        Lookups {
            inventory,
            services: services.services,
        },
    )
}

#[cfg(test)]
impl State {
    /// Opens a dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        let known = uplink_osops::attribution::KnownLocation {
            pattern: "/x".into(),
            category: uplink_osops::attribution::Category::Cache,
            safety: uplink_osops::attribution::Safety::UseTool { command: None },
            label: "Cache",
            hint: "Clean it with its own tool.",
        };
        self.cleanup = Some(CleanupHint::new("Cache", &known, false));
        Message::Cleanup(cleanup_hint::Message::Close)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_subscribes_while_hidden_and_idle() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        assert!(!state.wants_subscription());
        let _ = state.set_visible(true);
        assert!(state.wants_subscription());
        let _ = state.set_visible(false);
        assert!(!state.wants_subscription());
        assert!(!state.is_animating(&ctx.clock));
    }

    fn first_listing(autoscan: bool) -> (State, AppCtx, String) {
        listing_in(autoscan, false)
    }

    fn listing_in(autoscan: bool, sandboxed: bool) -> (State, AppCtx, String) {
        let runtime = Box::leak(Box::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        ));
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.ui
            .set_ui_state_bool(keys::STORAGE_AUTOSCAN, autoscan, false);
        let dir =
            std::env::temp_dir().join(format!("uplink-storage-autoscan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.to_string_lossy().into_owned();
        let volume = serde_json::from_value(serde_json::json!({
            "id": "test:autoscan", "label": null, "mount_paths": [path],
            "fs_type": "ext4", "kind": "fixed", "total_bytes": 100, "free_bytes": 50,
            "available_to_user_bytes": 50, "is_system": false, "read_only": false,
            "state": {"state": "ready"}, "scan_roots": [path],
        }))
        .unwrap();
        let mut state = State::new(&ctx);
        state.cache = None;
        state.sandboxed = sandboxed;
        state.generation = 1;
        let list = VolumeList {
            volumes: vec![volume],
            hidden_volumes: 0,
        };
        let _ = state.on_listed(1, Ok(list), &mut ctx);
        (state, ctx, "test:autoscan".into())
    }

    #[test]
    fn the_autoscan_state_starts_the_open_volume_once_listed() {
        let (state, _ctx, id) = first_listing(true);
        assert!(state.model.get(&id).unwrap().slot.is_busy());
        assert!(!state.autoscan);
    }

    #[test]
    fn a_volume_is_not_scanned_unasked() {
        let (state, _ctx, id) = first_listing(false);
        assert!(!state.model.get(&id).unwrap().slot.is_busy());
    }

    #[test]
    fn a_sandbox_never_scans_its_own_files() {
        let (mut state, _ctx, id) = listing_in(true, true);
        assert!(!state.model.get(&id).unwrap().slot.is_busy());
        let _ = state.request_scan(&id);
        assert!(!state.model.get(&id).unwrap().slot.is_busy());
        assert!(state.run.is_none());
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn a_release_build_ignores_the_folder_source() {
        assert!(!uses_demo_source());
    }

    #[test]
    fn elapsed_time_reads_as_seconds_then_minutes() {
        assert_eq!(elapsed_label(Duration::from_secs(5)), "5s");
        assert_eq!(elapsed_label(Duration::from_secs(125)), "2m 05s");
    }
}
