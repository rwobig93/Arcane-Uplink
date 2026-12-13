//! Storage tab: the volume overview, scan lifecycle and saved scans, with
//! attribution of disk space to apps, services and well-known locations.
//!
//! Scans run in this process as the signed-in user (or through the NTFS fast
//! scan with an administrator prompt), so the tab works without the agent.
//! Nothing runs while the tab is hidden and no scan is active.

pub mod attribution;
pub mod cache;
pub mod fast_scan;
pub mod model;
pub mod runner;
mod volumes;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::event::{self, Event, Status as EventStatus};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length, Subscription, Task};
use uplink_osops::attribution::{KnownLocations, PackageOwners, ServiceLocations};
use uplink_osops::scan::{ScanTree, SizeMode};
use uplink_osops::volumes::{VolumeList, DEFAULT_PROBE_TIMEOUT};
use uplink_proto::installs::PackageRecord;

use self::attribution::{Attribution, Attributor};
use self::cache::{CacheLoad, CacheSave, StorageCache, CORRUPT_TOAST};
use self::model::{
    banners, BannerTone, Remedy, ScanDecision, ScanEnv, ScanPlan, ScanSlot, StorageModel,
    VolumeView,
};
use self::runner::{RunEnd, RunEvent, ScanRun};
use crate::config::keys;
use crate::features::installs::client::InstallsClient;
use crate::format::units::format_size;
use crate::kit::bar::BarState;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, chip, small_button};
use crate::kit::last_updated::now_ms;
use crate::kit::panel::Panel;
use crate::kit::toast::ToastOptions;
use crate::motion::{Animate, MotionClock};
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
    },
    Saved {
        volume: String,
        tree: Arc<ScanTree>,
        result: CacheSave,
    },
    /// Escape was pressed.
    Dismiss,
    Noop,
}

/// A question waiting for the user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// Stop `running` to scan `wanted` instead.
    StopRunning { running: String, wanted: String },
    ConfirmNetwork(String),
}

struct ActiveRun {
    id: u64,
    volume: String,
    run: ScanRun,
}

pub struct State {
    model: StorageModel,
    bars: HashMap<String, BarState>,
    cache: Option<StorageCache>,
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
    pub fn new(ctx: &AppCtx) -> Self {
        let env = ScanEnv::current();
        let size_mode = ctx
            .ui
            .ui_state_or(keys::STORAGE_SIZE_MODE, SizeMode::Allocated);
        let fast_scan = ctx
            .ui
            .ui_state_bool(keys::STORAGE_FAST_SCAN, env.fast_scan_default());
        let selected = ctx.ui.ui_state::<String>(keys::STORAGE_SELECTED_VOLUME);
        Self {
            model: StorageModel::new(env, size_mode, fast_scan, selected),
            bars: HashMap::new(),
            cache: StorageCache::for_current_user(),
            host: ctx.host.clone(),
            visible: false,
            generation: 0,
            listing: false,
            pruned: false,
            run: None,
            next_run: 0,
            pending: None,
            queued: None,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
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
            Message::DismissPending | Message::Dismiss => {
                self.pending = None;
                Task::none()
            }
            Message::Run { run, event } => self.on_run(run, event, ctx),
            Message::Attributed {
                volume,
                tree,
                attribution,
            } => {
                self.model.attributed(&volume, &tree, attribution);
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
        if let Some(view) = self.model.selected_view() {
            page = page.push(self.detail(view, p));
        }
        crate::kit::scroll::ScrollPage::new(page).view(p)
    }

    /// Tells the tab whether it is on screen; showing it reads the drives again.
    pub fn set_visible(&mut self, visible: bool) -> Task<Message> {
        if self.visible == visible {
            return Task::none();
        }
        self.visible = visible;
        if visible {
            self.refresh()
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
        if self.pending.is_some() {
            subscriptions.push(event::listen_with(escape_message));
        }
        Subscription::batch(subscriptions)
    }

    /// Only the usage bars ease.
    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.visible && self.bars.values().any(|bar| bar.is_animating(clock))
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
        ctx.set_ui_state(keys::STORAGE_FAST_SCAN, on, self.model.env.fast_scan_default());
        self.model.fast_scan = on;
    }

    fn request_scan(&mut self, id: &str) -> Task<Message> {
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
                    tokio::task::spawn_blocking(move || join(&joined, &inventory)).await;
                (volume, tree, attribution.ok())
            },
            |(volume, tree, attribution)| match attribution {
                Some(attribution) => Message::Attributed {
                    volume,
                    tree,
                    attribution: Arc::new(attribution),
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
            ScanSlot::Ready(ready) => self.result(view, ready, p),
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
            action_button(p, "Rescan", ButtonKind::Ghost, Some(Message::Scan(id.clone()))),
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

fn escape_message(event: Event, status: EventStatus, _window: iced::window::Id) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        }) if status == EventStatus::Ignored => Some(Message::Dismiss),
        _ => None,
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn list_volumes() -> Result<VolumeList, String> {
    Ok(uplink_osops::volumes::Volumes::shared().list(DEFAULT_PROBE_TIMEOUT))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn list_volumes() -> Result<VolumeList, String> {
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
fn join(tree: &ScanTree, inventory: &[PackageRecord]) -> Attribution {
    let attributor = Attributor::current();
    let services = ServiceLocations::load();
    let known = KnownLocations::for_current_user();
    let queries = attributor.owner_queries(tree);
    let owners = if queries.is_empty() {
        HashMap::new()
    } else {
        PackageOwners::system().lookup(&queries).owners
    };
    attributor.build(tree, inventory, &services.services, &known, &owners)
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

    #[test]
    fn elapsed_time_reads_as_seconds_then_minutes() {
        assert_eq!(elapsed_label(Duration::from_secs(5)), "5s");
        assert_eq!(elapsed_label(Duration::from_secs(125)), "2m 05s");
    }
}
