//! The explorer under a finished scan: folders, largest files, file types and the app, service
//! and category roll-ups, with one search box and a few filters over them.
//!
//! [`Explorer`] holds only what the screen needs - which view is open, the expanded folders, the
//! filter and the rows of the open view. Rows are rebuilt from the scan tree when something
//! changed, never per frame, and a view only ever holds the rows that are visible.

pub mod edit;
pub mod files;
pub mod folders;
pub mod groups;
pub mod measure;
pub mod rescan;
pub mod rows;
pub mod search;
pub mod types;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_osops::attribution::Category;
use uplink_osops::scan::{DirId, ScanTree, SizeMode};

use self::folders::{FolderSource, OrderCache};
use self::groups::{GroupKind, GroupSource};
pub use self::rows::{Row, RowKey};
use self::search::{SearchOutcome, SearchRequest, CAP_NOTE, FILE_LIMIT};
use super::cleanup_hint::CleanupHint;
use super::model::ReadyScan;
use super::Message as StorageMessage;
use crate::features::resources::storage::attribution::GroupKey;
use crate::kit::context_area::ContextTrigger;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{chip, small_button};
use crate::kit::search_field::SearchField;
use crate::kit::table::{table, Column, ExpandSet, Outcome, TableKey, TableMessage, TableState};
use crate::theme::{ButtonKind, Palette};

/// How long typing pauses before the folders are searched.
pub const SEARCH_DELAY: Duration = Duration::from_millis(250);
/// Height of the table; the page scrolls around it.
const TABLE_HEIGHT: f32 = 520.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Folders,
    Files,
    Types,
    Apps,
    Services,
    Categories,
}

impl View {
    pub const ALL: [View; 6] = [
        View::Folders,
        View::Files,
        View::Types,
        View::Apps,
        View::Services,
        View::Categories,
    ];

    pub fn label(self) -> &'static str {
        match self {
            View::Folders => "Folders",
            View::Files => "Largest files",
            View::Types => "Types",
            View::Apps => "Apps",
            View::Services => "Services",
            View::Categories => "Categories",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            View::Folders => "folders",
            View::Files => "files",
            View::Types => "types",
            View::Apps => "apps",
            View::Services => "services",
            View::Categories => "categories",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.slug() == slug)
    }

    fn group_kind(self) -> Option<GroupKind> {
        match self {
            View::Apps => Some(GroupKind::Apps),
            View::Services => Some(GroupKind::Services),
            View::Categories => Some(GroupKind::Categories),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    View(View),
    Table(TableMessage),
    Key(TableKey),
    /// Left (collapse) or Right (expand) on the selected row.
    Fold(bool),
    Search(String),
    /// The typing pause of generation `.0` ended.
    SearchDue(u64),
    Searched {
        generation: u64,
        version: u64,
        outcome: Arc<SearchOutcome>,
    },
    Category(Option<Category>),
    LargeOnly(bool),
    ClearType,
    Navigate(Option<DirId>),
    Measure(DirId),
    Rescan(DirId),
    CancelRescan,
    Hint(super::cleanup_hint::Message),
}

/// What the owner has to do after [`Explorer::update`].
#[derive(Debug, Clone)]
pub enum Event {
    None,
    /// Wait for the typing pause, then send [`Message::SearchDue`].
    Debounce(u64),
    /// Run [`search::run`] for this request.
    Search {
        generation: u64,
        version: u64,
        request: SearchRequest,
    },
    Menu {
        row: usize,
        trigger: ContextTrigger,
    },
    Measure(DirId),
    Rescan(DirId),
    CancelRescan,
    Copied(crate::kit::command_block::Copied),
    ViewChanged(View),
}

/// What the explorer reads from the open volume.
pub struct Source<'a> {
    pub volume: &'a str,
    pub scan: &'a ReadyScan,
    pub mode: SizeMode,
    /// Space the drive uses that the scan did not find, when that means something.
    pub unaccounted: Option<u64>,
    /// Measuring with administrator rights can be offered.
    pub measure_allowed: bool,
    pub windows: bool,
}

/// What the view shows besides the rows.
pub struct ViewInfo {
    /// A rescan of one folder is running.
    pub rescan: Option<RescanStatus>,
}

#[derive(Debug, Clone)]
pub struct RescanStatus {
    pub folder: String,
    pub detail: String,
}

/// Where the folder search stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchState {
    Idle,
    /// Typing has not paused yet.
    Waiting,
    Running,
}

pub struct Explorer {
    view: View,
    focus: Option<DirId>,
    expanded: ExpandSet,
    opened_groups: ExpandSet,
    rows: Vec<Row>,
    table: TableState,
    columns: Vec<Column<Row, StorageMessage>>,
    query: String,
    category: Option<Category>,
    large_only: bool,
    type_filter: Option<String>,
    outcome: Option<Arc<SearchOutcome>>,
    search: SearchState,
    search_generation: u64,
    /// Bumped whenever the tree changes, so an old answer is not applied to a new tree.
    version: u64,
    orders: OrderCache,
    measured: HashSet<DirId>,
    rescanned: HashSet<DirId>,
    crumbs: Vec<(String, DirId)>,
    volume: Option<String>,
    tree_ptr: usize,
    mode: Option<SizeMode>,
    dirty: bool,
    hint: Option<CleanupHint>,
    /// The scan has no attribution yet, so the roll-ups cannot be shown.
    waiting_for_attribution: bool,
    capped: bool,
    threshold_note: String,
}

impl std::fmt::Debug for Explorer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Explorer")
            .field("view", &self.view)
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl Explorer {
    pub fn new(view: View) -> Self {
        let mut table = TableState::default();
        table.set_row_context(true);
        Self {
            view,
            focus: None,
            expanded: ExpandSet::default(),
            opened_groups: ExpandSet::default(),
            rows: Vec::new(),
            table,
            columns: Self::columns_for(view),
            query: String::new(),
            category: None,
            large_only: false,
            type_filter: None,
            outcome: None,
            search: SearchState::Idle,
            search_generation: 0,
            version: 0,
            orders: OrderCache::default(),
            measured: HashSet::new(),
            rescanned: HashSet::new(),
            crumbs: Vec::new(),
            volume: None,
            tree_ptr: 0,
            mode: None,
            dirty: true,
            hint: None,
            waiting_for_attribution: false,
            capped: false,
            threshold_note: String::new(),
        }
    }

    fn columns_for(view: View) -> Vec<Column<Row, StorageMessage>> {
        match view {
            View::Folders => folders::columns(),
            View::Files => files::columns(),
            View::Types => types::columns(),
            View::Apps | View::Services | View::Categories => groups::columns(),
        }
    }

    pub fn view_kind(&self) -> View {
        self.view
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn row(&self, index: usize) -> Option<&Row> {
        self.rows.get(index)
    }

    pub fn selected(&self) -> Option<&Row> {
        self.table.selected().and_then(|index| self.rows.get(index))
    }

    pub fn focus(&self) -> Option<DirId> {
        self.focus
    }

    pub fn measured(&self) -> &HashSet<DirId> {
        &self.measured
    }

    pub fn rescanned(&self) -> &HashSet<DirId> {
        &self.rescanned
    }

    pub fn hint(&self) -> Option<&CleanupHint> {
        self.hint.as_ref()
    }

    pub fn has_filters(&self) -> bool {
        self.request().is_active()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn search_version(&self) -> u64 {
        self.version
    }

    pub fn request(&self) -> SearchRequest {
        SearchRequest {
            query: self.query.clone(),
            category: self.category,
            large_only: self.large_only,
            ext: self.type_filter.clone(),
            focus: self.focus,
        }
    }

    /// Marks a folder as measured with administrator rights.
    pub fn mark_measured(&mut self, id: DirId) {
        self.measured.insert(id);
        self.touch();
    }

    /// Marks a folder as rescanned by the walker as the signed-in user.
    pub fn mark_rescanned(&mut self, id: DirId) {
        self.rescanned.insert(id);
        self.touch();
    }

    /// The tree was changed in place (a delete, a measurement, a rescan); the folder you were
    /// in stays, the cached orders and any search answer go.
    pub fn tree_changed(&mut self, tree: &Arc<ScanTree>) {
        self.tree_ptr = Arc::as_ptr(tree) as usize;
        self.version += 1;
        self.orders.clear();
        self.outcome = None;
        self.search = SearchState::Idle;
        if self.focus.is_some_and(|id| !tree.contains(id)) {
            self.focus = None;
        }
        self.measured.retain(|id| tree.contains(*id));
        self.rescanned.retain(|id| tree.contains(*id));
        self.touch();
    }

    /// Something shown changed (attribution arrived, sizes mode, measured set).
    pub fn touch(&mut self) {
        self.dirty = true;
    }

    /// The roll-ups were joined again: category filters and the grouped views need fresh answers.
    pub fn attribution_changed(&mut self) {
        self.outcome = None;
        self.search = SearchState::Idle;
        self.dirty = true;
    }

    /// A different volume or a new scan result: start over at the top.
    fn reset(&mut self, volume: &str, tree: &Arc<ScanTree>) {
        self.volume = Some(volume.to_owned());
        self.tree_ptr = Arc::as_ptr(tree) as usize;
        self.focus = None;
        self.expanded = ExpandSet::default();
        for id in folders::default_expanded(tree) {
            self.expanded.set(u64::from(id.0), true);
        }
        self.opened_groups = ExpandSet::default();
        self.orders.clear();
        self.measured.clear();
        self.rescanned.clear();
        self.outcome = None;
        self.search = SearchState::Idle;
        self.version += 1;
        self.table.select(None);
        self.dirty = true;
    }

    /// Rebuilds the rows when something changed. Returns a search to run when the filter is
    /// active and has no answer for the tree yet.
    pub fn refresh(&mut self, source: &Source<'_>) -> Option<Event> {
        let tree = &source.scan.tree;
        let ptr = Arc::as_ptr(tree) as usize;
        let mut event = None;
        if self.volume.as_deref() != Some(source.volume) || self.tree_ptr != ptr {
            self.reset(source.volume, tree);
        }
        if self.mode != Some(source.mode) {
            self.mode = Some(source.mode);
            self.orders.clear();
            self.dirty = true;
        }
        let waiting = self.view.group_kind().is_some() && source.scan.attribution.is_none();
        if waiting != self.waiting_for_attribution {
            self.waiting_for_attribution = waiting;
            self.dirty = true;
        }
        if self.request().is_active()
            && self.outcome.is_none()
            && self.search == SearchState::Idle
            && event.is_none()
        {
            // A change dropped the answer; ask again.
            event = Some(self.start_search());
        }
        if self.dirty {
            self.rebuild(source);
        }
        event
    }

    fn start_search(&mut self) -> Event {
        self.search_generation += 1;
        self.search = SearchState::Running;
        self.outcome = None;
        Event::Search {
            generation: self.search_generation,
            version: self.version,
            request: self.request(),
        }
    }

    fn rebuild(&mut self, source: &Source<'_>) {
        self.dirty = false;
        let tree: &ScanTree = &source.scan.tree;
        let selected = self.selected().map(|row| row.key.clone());
        let request = self.request();
        let pending = request.is_active() && self.outcome.is_none();
        let outcome = self.outcome.clone();
        let scan_total = tree.totals();
        let total = match source.mode {
            SizeMode::Allocated => scan_total.alloc,
            SizeMode::Logical => scan_total.logical,
        };
        self.capped = false;
        self.threshold_note = files::threshold_note(tree);
        self.rows = match self.view {
            View::Folders => {
                let filter = outcome.as_deref().filter(|_| request.filters_folders());
                if request.filters_folders() && filter.is_none() {
                    Vec::new()
                } else {
                    self.capped = filter.is_some_and(|f| f.capped);
                    let folder_source = FolderSource {
                        tree,
                        attribution: source.scan.attribution.as_deref(),
                        mode: source.mode,
                        unaccounted: source.unaccounted,
                        measure_allowed: source.measure_allowed,
                        measured: &self.measured,
                        rescanned: &self.rescanned,
                        filter,
                    };
                    // A filter shows the way to each match.
                    if let Some(filter) = filter {
                        for id in &filter.ancestors {
                            self.expanded.set(u64::from(id.0), true);
                        }
                    }
                    folders::rows(&folder_source, self.focus, &self.expanded, &mut self.orders)
                }
            }
            View::Files => {
                let ids = if request.is_active() {
                    outcome.map(|o| o.files.clone()).unwrap_or_default()
                } else {
                    tree.largest_files(FILE_LIMIT, self.focus)
                };
                if pending {
                    Vec::new()
                } else {
                    files::rows(
                        tree,
                        source.scan.attribution.as_deref(),
                        source.mode,
                        &ids,
                        total,
                    )
                }
            }
            View::Types => types::rows(tree, source.mode, self.focus, &self.query),
            View::Apps | View::Services | View::Categories => {
                match (self.view.group_kind(), source.scan.attribution.as_deref()) {
                    (Some(kind), Some(attribution)) => groups::rows(
                        &GroupSource {
                            kind,
                            tree,
                            attribution,
                            mode: source.mode,
                            windows: source.windows,
                            query: &self.query,
                            category: self.category,
                            measured: &self.measured,
                            measure_allowed: source.measure_allowed,
                        },
                        &self.opened_groups,
                    ),
                    _ => Vec::new(),
                }
            }
        };
        self.crumbs = self.crumbs_for(tree);
        self.table.apply(&self.rows, &self.columns);
        let restored = selected.and_then(|key| self.rows.iter().position(|row| row.key == key));
        self.table.select(restored);
        self.hint = self.hint_for_selection(source);
    }

    fn hint_for_selection(&self, source: &Source<'_>) -> Option<CleanupHint> {
        let attribution = source.scan.attribution.as_deref()?;
        let row = self.selected()?;
        let known = match &row.key {
            RowKey::Group(key @ GroupKey::Category(_)) => attribution
                .by_category()
                .iter()
                .find(|group| group.key == *key)?
                .nodes
                .iter()
                .find_map(|node| match node {
                    uplink_osops::scan::NodeRef::Dir(id) => attribution.for_dir(*id).known,
                    uplink_osops::scan::NodeRef::File(id) => {
                        attribution.for_file(*id, &source.scan.tree).known
                    }
                })?,
            RowKey::Dir(id) if self.view == View::Folders => attribution.for_dir(*id).known?,
            _ => return None,
        };
        let hint = CleanupHint::new(row.name.clone(), known, source.windows);
        hint.has_advice().then_some(hint)
    }

    fn crumbs_for(&self, tree: &ScanTree) -> Vec<(String, DirId)> {
        let mut chain = Vec::new();
        let mut current = self.focus;
        while let Some(id) = current {
            if !tree.contains(id) {
                break;
            }
            chain.push((tree.display_name(id), id));
            current = tree.node(id).parent();
        }
        chain.reverse();
        chain
    }

    pub fn set_view(&mut self, view: View) {
        if self.view != view {
            self.view = view;
            self.columns = Self::columns_for(view);
            self.table = {
                let mut table = TableState::default();
                table.set_row_context(true);
                table
            };
            self.rows.clear();
            self.dirty = true;
        }
    }

    /// Clears the text and the filters (Escape). Returns whether anything was active.
    pub fn clear_filters(&mut self) -> Option<Event> {
        if !self.request().is_active() {
            return None;
        }
        self.query.clear();
        self.category = None;
        self.large_only = false;
        self.type_filter = None;
        self.outcome = None;
        self.search = SearchState::Idle;
        self.search_generation += 1;
        self.dirty = true;
        Some(Event::None)
    }

    /// Shows the largest files of one type (menu action).
    pub fn show_files_of_type(&mut self, ext: String) -> Event {
        self.view = View::Files;
        self.columns = Self::columns_for(View::Files);
        self.table = {
            let mut table = TableState::default();
            table.set_row_context(true);
            table
        };
        self.type_filter = Some(ext);
        self.dirty = true;
        self.start_search()
    }

    pub fn update(&mut self, message: Message) -> Event {
        match message {
            Message::View(view) => {
                self.set_view(view);
                Event::ViewChanged(view)
            }
            Message::Table(message) => self.on_table(message),
            Message::Key(key) => {
                let outcome = self.table.navigate(key);
                self.on_outcome(outcome)
            }
            Message::Fold(open) => {
                self.fold_selected(open);
                Event::None
            }
            Message::Search(query) => {
                self.query = query;
                self.search_generation += 1;
                self.outcome = None;
                self.dirty = true;
                if self.request().is_active() {
                    self.search = SearchState::Waiting;
                    Event::Debounce(self.search_generation)
                } else {
                    self.search = SearchState::Idle;
                    Event::None
                }
            }
            Message::SearchDue(generation) => {
                if generation == self.search_generation && self.request().is_active() {
                    self.start_search()
                } else {
                    Event::None
                }
            }
            Message::Searched {
                generation,
                version,
                outcome,
            } => {
                if generation == self.search_generation && version == self.version {
                    self.outcome = Some(outcome);
                    self.search = SearchState::Idle;
                    self.dirty = true;
                }
                Event::None
            }
            Message::Category(category) => {
                self.category = if self.category == category {
                    None
                } else {
                    category
                };
                self.refilter()
            }
            Message::LargeOnly(on) => {
                self.large_only = on;
                self.refilter()
            }
            Message::ClearType => {
                self.type_filter = None;
                self.refilter()
            }
            Message::Navigate(focus) => {
                self.focus = focus;
                self.table.select(None);
                self.table.scroll_to_position(0);
                self.dirty = true;
                if self.request().is_active() {
                    return self.start_search();
                }
                Event::None
            }
            Message::Measure(id) => Event::Measure(id),
            Message::Rescan(id) => Event::Rescan(id),
            Message::CancelRescan => Event::CancelRescan,
            Message::Hint(message) => match self.hint.as_mut().and_then(|h| h.update(message)) {
                Some(copied) => Event::Copied(copied),
                None => Event::None,
            },
        }
    }

    fn refilter(&mut self) -> Event {
        self.dirty = true;
        self.outcome = None;
        self.search_generation += 1;
        if self.request().is_active() {
            self.start_search()
        } else {
            self.search = SearchState::Idle;
            Event::None
        }
    }

    fn on_table(&mut self, message: TableMessage) -> Event {
        let context = match &message {
            TableMessage::Context { row, trigger } => Some((*row, *trigger)),
            _ => None,
        };
        let outcome = self.table.update(message, &self.rows, &self.columns);
        let event = self.on_outcome(outcome);
        match context {
            Some((row, trigger)) => Event::Menu { row, trigger },
            None => event,
        }
    }

    fn on_outcome(&mut self, outcome: Outcome) -> Event {
        match outcome {
            Outcome::Selected(_) => {
                self.dirty = true;
                Event::None
            }
            Outcome::Toggled(index) => {
                self.toggle(index);
                Event::None
            }
            Outcome::Activated(index) => self.activate(index),
            Outcome::Reordered | Outcome::None => Event::None,
        }
    }

    fn toggle(&mut self, index: usize) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        match &row.key {
            RowKey::Dir(id) => self.expanded.toggle(u64::from(id.0)),
            RowKey::Group(key) => self.opened_groups.toggle(groups::expand_key(*key)),
            _ => return,
        }
        self.dirty = true;
    }

    fn activate(&mut self, index: usize) -> Event {
        let Some(row) = self.rows.get(index) else {
            return Event::None;
        };
        match &row.key {
            RowKey::Dir(id)
                if self.view == View::Folders && row.tree.has_children && !row.marks.pseudo =>
            {
                let id = *id;
                self.update(Message::Navigate(Some(id)))
            }
            RowKey::Group(_) => {
                self.toggle(index);
                Event::None
            }
            _ => Event::None,
        }
    }

    fn fold_selected(&mut self, open: bool) {
        let Some(row) = self.selected() else {
            return;
        };
        match (&row.key, row.tree.has_children) {
            (RowKey::Dir(id), true) => self.expanded.set(u64::from(id.0), open),
            (RowKey::Group(key), true) => {
                self.opened_groups.set(groups::expand_key(*key), open);
            }
            _ => return,
        }
        self.dirty = true;
    }

    pub fn scroll_task<M: Send + 'static>(&mut self) -> iced::Task<M> {
        self.table.scroll_task()
    }

    pub fn view<'a>(&'a self, p: Palette, info: &ViewInfo) -> Element<'a, StorageMessage> {
        let mut page = column![self.controls(p)].spacing(10).width(Length::Fill);
        for note in self.notes(p, info) {
            page = page.push(note);
        }
        if self.view == View::Folders || self.view == View::Files {
            page = page.push(self.breadcrumb(p, info));
        }
        page = page.push(self.body(p));
        if let Some(hint) = &self.hint {
            page = page.push(self.hint_panel(hint, p));
        }
        page.into()
    }

    fn controls<'a>(&'a self, p: Palette) -> Element<'a, StorageMessage> {
        let views = row(View::ALL.into_iter().map(|view| {
            chip(
                p,
                view.label(),
                self.view == view,
                StorageMessage::Explorer(Message::View(view)),
            )
        }))
        .spacing(4);
        let placeholder = match self.view {
            View::Folders => "Filter folders by name or location",
            View::Files => "Filter files by name or location",
            View::Types => "Filter types",
            _ => "Filter by name",
        };
        let search = SearchField::new(placeholder, &self.query, |text| {
            StorageMessage::Explorer(Message::Search(text))
        })
        .width(300)
        .view(p);
        let mut filters = row![chip(
            p,
            "Files over 1 GB",
            self.large_only,
            StorageMessage::Explorer(Message::LargeOnly(!self.large_only)),
        ),]
        .spacing(4)
        .align_y(Alignment::Center);
        for category in [
            Category::Cache,
            Category::BrowserCache,
            Category::Temp,
            Category::Logs,
            Category::Downloads,
        ] {
            filters = filters.push(chip(
                p,
                category.label(),
                self.category == Some(category),
                StorageMessage::Explorer(Message::Category(Some(category))),
            ));
        }
        if let Some(ext) = &self.type_filter {
            let label = if ext.is_empty() {
                "Files without an extension".to_owned()
            } else {
                format!("Only .{ext} files")
            };
            filters = filters.push(small_button(
                p,
                format!("{label}  \u{00d7}"),
                ButtonKind::Primary,
                Some(StorageMessage::Explorer(Message::ClearType)),
            ));
        }
        column![
            views,
            row![search, filters].spacing(12).align_y(Alignment::Center)
        ]
        .spacing(8)
        .into()
    }

    fn notes<'a>(&'a self, p: Palette, info: &ViewInfo) -> Vec<Element<'a, StorageMessage>> {
        let mut notes: Vec<String> = Vec::new();
        if self.capped {
            notes.push(CAP_NOTE.to_owned());
        }
        if self.view == View::Files {
            notes.push(self.threshold_note.clone());
        }
        if let Some(rescan) = &info.rescan {
            notes.push(format!("Rescanning {}... {}", rescan.folder, rescan.detail));
        }
        if self.waiting_for_attribution {
            notes.push("Working out which apps and services use the space...".to_owned());
        }
        notes
            .into_iter()
            .map(|note| text(note).size(12).color(p.text_secondary).into())
            .collect()
    }

    fn breadcrumb<'a>(&'a self, p: Palette, info: &ViewInfo) -> Element<'a, StorageMessage> {
        let mut line = row![small_button(
            p,
            "All folders",
            if self.focus.is_none() {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            },
            Some(StorageMessage::Explorer(Message::Navigate(None))),
        )]
        .spacing(4)
        .align_y(Alignment::Center);
        for (name, id) in &self.crumbs {
            line = line.push(text("\u{203A}").size(12).color(p.text_muted));
            let current = self.focus == Some(*id);
            line = line.push(small_button(
                p,
                name.clone(),
                if current {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Ghost
                },
                Some(StorageMessage::Explorer(Message::Navigate(Some(*id)))),
            ));
        }
        line = line.push(space().width(Length::Fill));
        if let Some(focus) = self.focus {
            if info.rescan.is_some() {
                line = line.push(small_button(
                    p,
                    "Cancel rescan",
                    ButtonKind::Ghost,
                    Some(StorageMessage::Explorer(Message::CancelRescan)),
                ));
            } else {
                line = line.push(small_button(
                    p,
                    "Rescan this folder",
                    ButtonKind::Ghost,
                    Some(StorageMessage::Explorer(Message::Rescan(focus))),
                ));
            }
            if self.rescanned.contains(&focus) {
                line = line.push(text(folders::RESCANNED_NOTE).size(12).color(p.text_muted));
            }
        }
        line.into()
    }

    fn body<'a>(&'a self, p: Palette) -> Element<'a, StorageMessage> {
        if self.rows.is_empty() {
            let title = if self.request().is_active() && self.outcome.is_none() {
                "Searching..."
            } else if self.waiting_for_attribution {
                "Working out who uses the space..."
            } else if self.request().is_active() {
                "Nothing matches"
            } else {
                "Nothing to show here"
            };
            return container(EmptyState::new(title).view(p))
                .height(Length::Fixed(160.0))
                .width(Length::Fill)
                .into();
        }
        let tree = (self.view == View::Folders
            || matches!(self.view, View::Apps | View::Services | View::Categories))
        .then_some(rows::tree_info as fn(&Row) -> crate::kit::table::TreeInfo);
        container(table(
            &self.table,
            &self.rows,
            &self.columns,
            p,
            tree,
            |message| StorageMessage::Explorer(Message::Table(message)),
        ))
        .width(Length::Fill)
        .height(Length::Fixed(TABLE_HEIGHT))
        .into()
    }

    fn hint_panel<'a>(&'a self, hint: &'a CleanupHint, p: Palette) -> Element<'a, StorageMessage> {
        let body = column![
            text(hint.title().to_owned()).size(14).color(p.text),
            hint.body(p)
                .map(|message| StorageMessage::Explorer(Message::Hint(message))),
        ]
        .spacing(6);
        crate::kit::panel::Panel::new(body)
            .title("How to clean this up")
            .padding(10)
            .view(p)
    }
}

#[cfg(test)]
mod tests;
