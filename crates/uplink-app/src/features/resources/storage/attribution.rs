//! Who uses the space in a scan: installed apps, services and well-known
//! locations, joined per folder and notable file, with roll-ups for the
//! "By app", "By service" and "By category" views. Pure and blocking; run
//! it on a blocking task after each scan and after a subtree rescan.

use std::collections::HashMap;
use std::path::Path;

use uplink_osops::attribution::services::parse_image_path;
use uplink_osops::attribution::{
    Category, KnownLocation, KnownLocations, PathStyle, PathTrie, ServiceKind, ServiceLocation,
    TrieCursor,
};
use uplink_osops::scan::{DirFlags, DirId, FileId, NodeRef, ScanTree};
use uplink_proto::installs::{PackageRecord, PackageSourceKind};

/// A folder whose owned notable bytes are at least this share of one
/// package's belongs to that package.
const PACKAGE_SHARE: f64 = 0.8;
const NONE: u32 = u32::MAX;
/// The roll-up label for folders whose files come from several packages.
pub const SEVERAL_PACKAGES: &str = "Several packages";
pub const UNATTRIBUTED: &str = "Unattributed";
pub const UNREADABLE: &str = "Unreadable";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Confidence {
    /// The app's own install record names the folder.
    Exact,
    /// Inferred, for example from where the uninstaller lives.
    Likely,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRef {
    /// `None` for a Linux package found only in the package database.
    pub package_key: Option<String>,
    pub name: String,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRef {
    pub name: String,
    pub display_name: String,
    pub kind: ServiceKind,
}

/// The attribution of one folder or notable file, inherited from the
/// nearest attributed ancestor in each dimension.
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeAttribution<'a> {
    pub app: Option<&'a AppRef>,
    pub service: Option<&'a ServiceRef>,
    pub known: Option<&'a KnownLocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupKey {
    App(u32),
    Service(u32),
    Category(Category),
    Unattributed,
    Unreadable,
}

/// One row of a roll-up view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub key: GroupKey,
    pub label: String,
    pub bytes: u64,
    /// The folders and files where this group starts.
    pub nodes: Vec<NodeRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tags {
    app: u32,
    service: u32,
    known: u32,
}

impl Tags {
    const EMPTY: Tags = Tags {
        app: NONE,
        service: NONE,
        known: NONE,
    };

    fn get(&self, dimension: Dimension) -> u32 {
        match dimension {
            Dimension::App => self.app,
            Dimension::Service => self.service,
            Dimension::Known => self.known,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dimension {
    App,
    Service,
    Known,
}

#[derive(Debug, Clone, Default)]
pub struct Attribution {
    apps: Vec<AppRef>,
    services: Vec<ServiceRef>,
    known: Vec<KnownLocation>,
    dirs: Vec<Tags>,
    files: HashMap<u32, Tags>,
    by_app: Vec<Group>,
    by_service: Vec<Group>,
    by_category: Vec<Group>,
}

impl Attribution {
    pub fn for_dir(&self, id: DirId) -> NodeAttribution<'_> {
        self.dirs
            .get(id.0 as usize)
            .map(|tags| self.resolve(*tags))
            .unwrap_or_default()
    }

    pub fn for_file(&self, id: FileId, tree: &ScanTree) -> NodeAttribution<'_> {
        match self.files.get(&id.0) {
            Some(tags) => self.resolve(*tags),
            None => self.for_dir(tree.file(id).dir()),
        }
    }

    fn resolve(&self, tags: Tags) -> NodeAttribution<'_> {
        NodeAttribution {
            app: self.apps.get(tags.app as usize),
            service: self.services.get(tags.service as usize),
            known: self.known.get(tags.known as usize),
        }
    }

    pub fn app(&self, index: u32) -> Option<&AppRef> {
        self.apps.get(index as usize)
    }

    pub fn service(&self, index: u32) -> Option<&ServiceRef> {
        self.services.get(index as usize)
    }

    /// Largest first, then "Unattributed" and "Unreadable"; the bytes add
    /// up to the scan total.
    pub fn by_app(&self) -> &[Group] {
        &self.by_app
    }

    pub fn by_service(&self) -> &[Group] {
        &self.by_service
    }

    pub fn by_category(&self) -> &[Group] {
        &self.by_category
    }
}

/// The per-user and per-system folders the app rules need.
#[derive(Debug, Clone)]
pub struct Attributor {
    style: PathStyle,
    system_root: Option<String>,
    local_app_data: Option<String>,
    home: Option<String>,
}

impl Attributor {
    pub fn current() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            style: PathStyle::native(),
            system_root: var("SystemRoot"),
            local_app_data: var("LOCALAPPDATA"),
            home: var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }),
        }
    }

    pub fn with(
        style: PathStyle,
        system_root: Option<String>,
        local_app_data: Option<String>,
        home: Option<String>,
    ) -> Self {
        Self {
            style,
            system_root,
            local_app_data,
            home,
        }
    }

    /// Notable files whose owning package to look up with
    /// `PackageOwners::lookup` (Linux; empty elsewhere). Personal folders
    /// are left out.
    pub fn owner_queries(&self, tree: &ScanTree) -> Vec<String> {
        if self.style != PathStyle::Unix {
            return Vec::new();
        }
        let home = self.home.as_deref().unwrap_or("/home");
        (0..tree.file_count() as u32)
            .map(FileId)
            .filter(|id| {
                !tree
                    .node(tree.file(*id).dir())
                    .flags
                    .contains(DirFlags::REMOVED)
            })
            .filter_map(|id| tree.utf8_file_path(id))
            .filter(|path| !path.starts_with(home) && !path.starts_with("/home/"))
            .collect()
    }

    /// Joins the scan with the inventory, services, known locations and
    /// (Linux) package owners from [`Self::owner_queries`].
    pub fn build(
        &self,
        tree: &ScanTree,
        inventory: &[PackageRecord],
        services: &[ServiceLocation],
        known: &KnownLocations,
        owners: &HashMap<String, String>,
    ) -> Attribution {
        let mut attribution = Attribution {
            known: known.locations().to_vec(),
            ..Attribution::default()
        };
        let app_index = self.app_index(inventory, &mut attribution.apps);
        let service_index = self.service_index(services, &mut attribution.services);

        let count = tree.dir_count();
        let mut tags = vec![Tags::EMPTY; count];
        let mut starts = vec![Tags::EMPTY; count];
        // Only folders still on the way to an indexed path keep cursors, so the
        // rest of the tree costs one map miss per folder and no name lookup.
        let mut live: HashMap<u32, [TrieCursor; 3]> = HashMap::new();
        let roots: Vec<DirId> = tree.root_ids();
        for index in 0..count {
            let id = DirId(index as u32);
            let node = tree.node(id);
            if node.flags.contains(DirFlags::REMOVED) {
                continue;
            }
            let (inherited, cursor) = match node.parent() {
                Some(parent) if !roots.contains(&id) => {
                    let Some(parent_cursor) = live.get(&parent.0) else {
                        tags[index] = tags[parent.0 as usize];
                        continue;
                    };
                    let name = tree.display_name(id);
                    let cursor = [
                        step(&app_index, &parent_cursor[0], &name),
                        step(&service_index, &parent_cursor[1], &name),
                        known.step(&parent_cursor[2], &name),
                    ];
                    (tags[parent.0 as usize], cursor)
                }
                _ => {
                    let path = tree.path(id).to_string_lossy().into_owned();
                    (
                        Tags::EMPTY,
                        [
                            app_index.walk(&path),
                            service_index.walk(&path),
                            known.cursor(&path),
                        ],
                    )
                }
            };
            let own = Tags {
                app: app_index.value(&cursor[0]).copied().unwrap_or(NONE),
                service: service_index.value(&cursor[1]).copied().unwrap_or(NONE),
                known: known
                    .at(&cursor[2])
                    .and_then(|location| attribution.known.iter().position(|l| l == location))
                    .map_or(NONE, |position| position as u32),
            };
            starts[index] = own;
            tags[index] = merge(inherited, own);
            if cursor.iter().any(|c| !c.is_dead()) {
                live.insert(index as u32, cursor);
            }
        }

        let mut file_starts = HashMap::new();
        for file_index in 0..tree.file_count() as u32 {
            let id = FileId(file_index);
            let dir = tree.file(id).dir();
            let Some(cursor) = live.get(&dir.0) else {
                continue;
            };
            let name = tree.file_display_name(id);
            let own = Tags {
                app: app_index
                    .value(&step(&app_index, &cursor[0], &name))
                    .copied()
                    .unwrap_or(NONE),
                service: service_index
                    .value(&step(&service_index, &cursor[1], &name))
                    .copied()
                    .unwrap_or(NONE),
                known: known
                    .at(&known.step(&cursor[2], &name))
                    .and_then(|location| attribution.known.iter().position(|l| l == location))
                    .map_or(NONE, |position| position as u32),
            };
            if own != Tags::EMPTY {
                file_starts.insert(file_index, own);
                attribution
                    .files
                    .insert(file_index, merge(tags[dir.0 as usize], own));
            }
        }

        if !owners.is_empty() {
            self.attribute_packages(
                tree,
                owners,
                inventory,
                &mut attribution,
                &mut tags,
                &mut starts,
            );
        }

        attribution.dirs = tags;
        let direct = direct_bytes(tree, &attribution.files);
        attribution.by_app = rollup(
            tree,
            &attribution,
            &direct,
            &starts,
            &file_starts,
            Dimension::App,
        );
        attribution.by_service = rollup(
            tree,
            &attribution,
            &direct,
            &starts,
            &file_starts,
            Dimension::Service,
        );
        attribution.by_category = rollup(
            tree,
            &attribution,
            &direct,
            &starts,
            &file_starts,
            Dimension::Known,
        );
        attribution
    }

    fn app_index(&self, inventory: &[PackageRecord], apps: &mut Vec<AppRef>) -> PathTrie<u32> {
        let mut likely = Vec::new();
        let mut exact = Vec::new();
        for record in inventory.iter().filter(|record| !record.hidden) {
            let reference = |confidence| AppRef {
                package_key: Some(record.key.0.clone()),
                name: record.name.clone(),
                confidence,
            };
            let mut paths = Vec::new();
            if let Some(location) = record
                .install_location
                .as_deref()
                .filter(|l| !l.trim().is_empty())
            {
                paths.push(location.trim().trim_matches('"').to_string());
            }
            match &record.source {
                PackageSourceKind::Msix => {
                    if let (Some(local), Some(family)) =
                        (&self.local_app_data, record.extra.get("msix_family_name"))
                    {
                        paths.push(format!(r"{local}\Packages\{family}"));
                    }
                }
                PackageSourceKind::Flatpak => {
                    paths.push(format!("/var/lib/flatpak/app/{}", record.name));
                    if let Some(home) = &self.home {
                        paths.push(format!("{home}/.local/share/flatpak/app/{}", record.name));
                        paths.push(format!("{home}/.var/app/{}", record.name));
                    }
                }
                PackageSourceKind::Snap => {
                    paths.push(format!("/snap/{}", record.name));
                    if let Some(home) = &self.home {
                        paths.push(format!("{home}/snap/{}", record.name));
                    }
                }
                _ => {}
            }
            if !paths.is_empty() {
                let index = apps.len() as u32;
                apps.push(reference(Confidence::Exact));
                exact.extend(paths.into_iter().map(|path| (path, index)));
            } else if let Some(dir) = self.uninstaller_dir(record) {
                let index = apps.len() as u32;
                apps.push(reference(Confidence::Likely));
                likely.push((dir, index));
            }
        }
        let mut trie = PathTrie::new(self.style);
        for (path, index) in likely.into_iter().chain(exact) {
            trie.insert(&path, index);
        }
        trie
    }

    /// The folder of a Windows uninstaller that is not Windows' own and not
    /// `msiexec`, and is deeper than a top-level folder.
    fn uninstaller_dir(&self, record: &PackageRecord) -> Option<String> {
        if self.style != PathStyle::Windows {
            return None;
        }
        let system_root = self.system_root.as_deref().unwrap_or(r"C:\Windows");
        let raw = record.extra.get("uninstall_string")?;
        let binary = parse_image_path(raw, system_root, &|path| Path::new(path).is_file())?;
        let lower = binary.to_lowercase();
        if lower.ends_with("msiexec.exe") || lower.starts_with(&system_root.to_lowercase()) {
            return None;
        }
        let dir = Path::new(&binary).parent()?.to_string_lossy().into_owned();
        (self.style.segments(&dir).len() >= 3).then_some(dir)
    }

    fn service_index(
        &self,
        services: &[ServiceLocation],
        refs: &mut Vec<ServiceRef>,
    ) -> PathTrie<u32> {
        let mut trie = PathTrie::new(self.style);
        let system_root = self.system_root.as_deref().map(str::to_lowercase);
        for service in services {
            let index = refs.len() as u32;
            let mut indexed = false;
            for dir in &service.data_dirs {
                trie.insert(dir, index);
                indexed = true;
            }
            if let Some(binary) = &service.binary {
                trie.insert(binary, index);
                indexed = true;
                let own_folder = match self.style {
                    PathStyle::Windows => system_root
                        .as_deref()
                        .is_some_and(|root| !binary.to_lowercase().starts_with(root)),
                    PathStyle::Unix => binary.starts_with("/opt/"),
                };
                if let Some(dir) = Path::new(binary).parent().filter(|_| own_folder) {
                    let dir = dir.to_string_lossy();
                    if self.style.segments(&dir).len() >= 3 {
                        trie.insert(&dir, index);
                    }
                }
            }
            if indexed {
                refs.push(ServiceRef {
                    name: service.name.clone(),
                    display_name: service.display_name.clone(),
                    kind: service.kind,
                });
            }
        }
        trie
    }

    /// Gives unattributed folders to the package owning at least
    /// [`PACKAGE_SHARE`] of their notable-file bytes, else to
    /// [`SEVERAL_PACKAGES`].
    fn attribute_packages(
        &self,
        tree: &ScanTree,
        owners: &HashMap<String, String>,
        inventory: &[PackageRecord],
        attribution: &mut Attribution,
        tags: &mut [Tags],
        starts: &mut [Tags],
    ) {
        let mut by_dir: HashMap<u32, HashMap<&str, u64>> = HashMap::new();
        let mode = tree.size_mode();
        for file_index in 0..tree.file_count() as u32 {
            let id = FileId(file_index);
            let file = tree.file(id);
            if tags[file.dir().0 as usize].app != NONE {
                continue;
            }
            let Some(package) = tree.utf8_file_path(id).and_then(|path| owners.get(&path)) else {
                continue;
            };
            *by_dir
                .entry(file.dir().0)
                .or_default()
                .entry(package.as_str())
                .or_default() += file.size(mode);
        }
        let mut refs: HashMap<String, u32> = HashMap::new();
        let mut dirs: Vec<u32> = by_dir.keys().copied().collect();
        dirs.sort_unstable();
        for dir in dirs {
            let shares = &by_dir[&dir];
            let total: u64 = shares.values().sum();
            let (top, top_bytes) = shares
                .iter()
                .max_by_key(|(name, bytes)| (**bytes, std::cmp::Reverse(**name)))
                .map(|(name, bytes)| (*name, *bytes))
                .unwrap_or(("", 0));
            let name = if total > 0 && top_bytes as f64 >= total as f64 * PACKAGE_SHARE {
                top.to_string()
            } else {
                SEVERAL_PACKAGES.to_string()
            };
            let index = *refs.entry(name.clone()).or_insert_with(|| {
                let record = inventory.iter().find(|record| record.name == name);
                attribution.apps.push(AppRef {
                    package_key: record.map(|record| record.key.0.clone()),
                    name,
                    confidence: Confidence::Exact,
                });
                attribution.apps.len() as u32 - 1
            });
            starts[dir as usize].app = index;
            tags[dir as usize].app = index;
        }
        // Package folders were found after the top-down pass; pass them on
        // to descendants that have no app of their own.
        for index in 0..tags.len() {
            if let Some(parent) = tree.node(DirId(index as u32)).parent() {
                if starts[index].app == NONE && tags[index].app == NONE {
                    tags[index].app = tags[parent.0 as usize].app;
                }
            }
        }
    }
}

fn step(trie: &PathTrie<u32>, cursor: &TrieCursor, name: &str) -> TrieCursor {
    if cursor.is_dead() {
        return TrieCursor::default();
    }
    trie.step(cursor, &trie.style().fold(name))
}

fn merge(inherited: Tags, own: Tags) -> Tags {
    let pick = |own: u32, inherited: u32| if own != NONE { own } else { inherited };
    Tags {
        app: pick(own.app, inherited.app),
        service: pick(own.service, inherited.service),
        known: pick(own.known, inherited.known),
    }
}

/// Each folder's bytes not in a child folder or in a separately attributed
/// file.
fn direct_bytes(tree: &ScanTree, attributed_files: &HashMap<u32, Tags>) -> Vec<u64> {
    let mode = tree.size_mode();
    let mut direct: Vec<u64> = (0..tree.dir_count())
        .map(|index| {
            let node = tree.node(DirId(index as u32));
            if node.flags.contains(DirFlags::REMOVED) {
                0
            } else {
                node.size(mode)
            }
        })
        .collect();
    for index in 0..tree.dir_count() {
        let node = tree.node(DirId(index as u32));
        if node.flags.contains(DirFlags::REMOVED) {
            continue;
        }
        if let Some(parent) = node.parent() {
            let size = node.size(mode);
            let slot = &mut direct[parent.0 as usize];
            *slot = slot.saturating_sub(size);
        }
    }
    for &file_index in attributed_files.keys() {
        let file = tree.file(FileId(file_index));
        let slot = &mut direct[file.dir().0 as usize];
        *slot = slot.saturating_sub(file.size(mode));
    }
    direct
}

fn rollup(
    tree: &ScanTree,
    attribution: &Attribution,
    direct: &[u64],
    starts: &[Tags],
    file_starts: &HashMap<u32, Tags>,
    dimension: Dimension,
) -> Vec<Group> {
    let key_of = |index: u32| -> GroupKey {
        match dimension {
            Dimension::App => GroupKey::App(index),
            Dimension::Service => GroupKey::Service(index),
            Dimension::Known => GroupKey::Category(attribution.known[index as usize].category),
        }
    };
    let mut groups: HashMap<GroupKey, Group> = HashMap::new();
    let mut add = |key: GroupKey, bytes: u64, start: Option<NodeRef>| {
        let group = groups.entry(key).or_insert_with(|| Group {
            key,
            label: label(attribution, key),
            bytes: 0,
            nodes: Vec::new(),
        });
        group.bytes += bytes;
        group.nodes.extend(start);
    };
    for (index, bytes) in direct.iter().enumerate() {
        let node = tree.node(DirId(index as u32));
        if node.flags.contains(DirFlags::REMOVED) {
            continue;
        }
        let value = attribution.dirs[index].get(dimension);
        let key = if value != NONE {
            key_of(value)
        } else if node.flags.contains(DirFlags::UNREADABLE) {
            GroupKey::Unreadable
        } else {
            GroupKey::Unattributed
        };
        let start = starts[index].get(dimension);
        let starts_here = start != NONE
            && node
                .parent()
                .is_none_or(|parent| attribution.dirs[parent.0 as usize].get(dimension) != start);
        let marker = matches!(key, GroupKey::Unreadable) || starts_here;
        add(
            key,
            *bytes,
            marker.then_some(NodeRef::Dir(DirId(index as u32))),
        );
    }
    let mode = tree.size_mode();
    for (&file_index, tags) in &attribution.files {
        let file = tree.file(FileId(file_index));
        let value = tags.get(dimension);
        let key = if value != NONE {
            key_of(value)
        } else {
            let dir = attribution.dirs[file.dir().0 as usize].get(dimension);
            if dir != NONE {
                key_of(dir)
            } else {
                GroupKey::Unattributed
            }
        };
        let starts_here = file_starts
            .get(&file_index)
            .is_some_and(|own| own.get(dimension) != NONE);
        add(
            key,
            file.size(mode),
            starts_here.then_some(NodeRef::File(FileId(file_index))),
        );
    }
    let mut rows: Vec<Group> = groups.into_values().collect();
    rows.sort_by(|a, b| {
        let rank = |key: GroupKey| match key {
            GroupKey::Unattributed => 1,
            GroupKey::Unreadable => 2,
            _ => 0,
        };
        rank(a.key)
            .cmp(&rank(b.key))
            .then(b.bytes.cmp(&a.bytes))
            .then(a.label.cmp(&b.label))
    });
    rows
}

fn label(attribution: &Attribution, key: GroupKey) -> String {
    match key {
        GroupKey::App(index) => attribution.apps[index as usize].name.clone(),
        GroupKey::Service(index) => attribution.services[index as usize].display_name.clone(),
        GroupKey::Category(category) => category.label().to_string(),
        GroupKey::Unattributed => UNATTRIBUTED.to_string(),
        GroupKey::Unreadable => UNREADABLE.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_osops::attribution::{PathEnv, Safety};
    use uplink_osops::scan::model::units_from_str;
    use uplink_osops::scan::{BuildLimits, FileFlags, ScanTreeBuilder};
    use uplink_proto::installs::PackageKey;

    fn windows_tree() -> (ScanTree, HashMap<&'static str, DirId>) {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 1,
            ..BuildLimits::default()
        });
        let mut ids = HashMap::new();
        let root = builder.add_root(Path::new(r"C:\"), "vol");
        let mut dir = |builder: &mut ScanTreeBuilder, parent: DirId, name: &'static str, flags| {
            let id = builder.add_dir(parent, &units_from_str(name), flags);
            ids.insert(name, id);
            id
        };
        let pf = dir(&mut builder, root, "Program Files", DirFlags::empty());
        let app = dir(&mut builder, pf, "App", DirFlags::empty());
        let plugins = dir(&mut builder, app, "Plugins", DirFlags::empty());
        let windows = dir(&mut builder, root, "Windows", DirFlags::empty());
        let winsxs = dir(&mut builder, windows, "WinSxS", DirFlags::empty());
        let locked = dir(&mut builder, root, "Locked", DirFlags::UNREADABLE);
        let users = dir(&mut builder, root, "Users", DirFlags::empty());
        let file = |builder: &mut ScanTreeBuilder, parent: DirId, name: &str, size: u64| {
            builder.add_file(
                parent,
                &units_from_str(name),
                size,
                size,
                FileFlags::empty(),
            );
        };
        file(&mut builder, app, "app.exe", 1000);
        file(&mut builder, plugins, "plugin.dll", 300);
        file(&mut builder, winsxs, "big.cab", 5000);
        file(&mut builder, root, "pagefile.sys", 8000);
        file(&mut builder, users, "notes.txt", 70);
        file(&mut builder, windows, "explorer.exe", 400);
        let _ = locked;
        (builder.finish(), ids)
    }

    fn record(key: &str, name: &str, location: Option<&str>) -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey(key.to_string()),
            name,
            PackageSourceKind::WindowsRegistry,
        );
        record.install_location = location.map(str::to_string);
        record
    }

    fn attributor() -> Attributor {
        Attributor::with(
            PathStyle::Windows,
            Some(r"C:\Windows".into()),
            Some(r"C:\Users\me\AppData\Local".into()),
            Some(r"C:\Users\me".into()),
        )
    }

    fn known() -> KnownLocations {
        KnownLocations::for_env(&PathEnv::new(
            PathStyle::Windows,
            [("SystemRoot", r"C:\Windows"), ("SystemDrive", "C:")],
        ))
    }

    fn sum(groups: &[Group]) -> u64 {
        groups.iter().map(|group| group.bytes).sum()
    }

    #[test]
    fn every_view_adds_up_to_the_scan_total() {
        let (tree, _) = windows_tree();
        let inventory = [
            record("reg:app", "App", Some(r"C:\Program Files\App")),
            record(
                "reg:plugins",
                "Plugins",
                Some(r"C:\Program Files\App\Plugins"),
            ),
        ];
        let attribution = attributor().build(&tree, &inventory, &[], &known(), &HashMap::new());
        let total = tree.totals().alloc;
        assert_eq!(sum(attribution.by_app()), total);
        assert_eq!(sum(attribution.by_service()), total);
        assert_eq!(sum(attribution.by_category()), total);
    }

    #[test]
    fn a_node_under_two_attributed_ancestors_counts_once() {
        let (tree, ids) = windows_tree();
        let inventory = [
            record("reg:app", "App", Some(r"C:\Program Files\App")),
            record(
                "reg:plugins",
                "Plugins",
                Some(r"c:\program files\app\plugins"),
            ),
        ];
        let attribution = attributor().build(&tree, &inventory, &[], &known(), &HashMap::new());
        let bytes = |name: &str| {
            attribution
                .by_app()
                .iter()
                .find(|group| group.label == name)
                .map(|group| group.bytes)
        };
        assert_eq!(bytes("App"), Some(1000));
        assert_eq!(bytes("Plugins"), Some(300));
        assert_eq!(
            attribution
                .for_dir(ids["Plugins"])
                .app
                .map(|app| app.name.as_str()),
            Some("Plugins")
        );
        let app_group = attribution
            .by_app()
            .iter()
            .find(|g| g.label == "App")
            .unwrap();
        assert_eq!(app_group.nodes, [NodeRef::Dir(ids["App"])]);
    }

    #[test]
    fn known_locations_tag_folders_and_files() {
        let (tree, ids) = windows_tree();
        let attribution = attributor().build(&tree, &[], &[], &known(), &HashMap::new());
        let winsxs = attribution.for_dir(ids["WinSxS"]).known.unwrap();
        assert_eq!(winsxs.category, Category::ComponentStore);
        let page = (0..tree.file_count() as u32)
            .map(FileId)
            .find(|id| tree.file_display_name(*id) == "pagefile.sys")
            .unwrap();
        let tagged = attribution.for_file(page, &tree).known.unwrap();
        assert_eq!(tagged.safety, Safety::ManagedBySystem);
        let reserved = attribution
            .by_category()
            .iter()
            .find(|group| group.key == GroupKey::Category(Category::SystemReserved))
            .unwrap();
        assert_eq!(reserved.bytes, 8000);
        let unreadable = attribution
            .by_category()
            .iter()
            .find(|group| group.key == GroupKey::Unreadable)
            .unwrap();
        assert_eq!(unreadable.nodes, [NodeRef::Dir(ids["Locked"])]);
    }

    #[cfg(windows)]
    #[test]
    fn services_outside_windows_own_their_folder() {
        let (tree, ids) = windows_tree();
        let services = [ServiceLocation {
            name: "AppSvc".into(),
            display_name: "App Service".into(),
            binary: Some(r"C:\Program Files\App\app.exe".into()),
            data_dirs: Vec::new(),
            kind: ServiceKind::Service,
        }];
        let attribution = attributor().build(&tree, &[], &services, &known(), &HashMap::new());
        assert_eq!(
            attribution
                .for_dir(ids["App"])
                .service
                .map(|s| s.name.as_str()),
            Some("AppSvc")
        );
        assert!(attribution.for_dir(ids["Windows"]).service.is_none());
    }

    #[test]
    fn services_under_opt_own_their_folder() {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 1,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new("/"), "root");
        let opt = builder.add_dir(root, &units_from_str("opt"), DirFlags::empty());
        let app = builder.add_dir(opt, &units_from_str("app"), DirFlags::empty());
        let bin = builder.add_dir(app, &units_from_str("bin"), DirFlags::empty());
        let usr = builder.add_dir(root, &units_from_str("usr"), DirFlags::empty());
        let tree = builder.finish();
        let services = [ServiceLocation {
            name: "app.service".into(),
            display_name: "App Service".into(),
            binary: Some("/opt/app/bin/app".into()),
            data_dirs: Vec::new(),
            kind: ServiceKind::Service,
        }];
        let attributor = Attributor::with(PathStyle::Unix, None, None, Some("/home/me".into()));
        let known = KnownLocations::for_env(&PathEnv::new(PathStyle::Unix, [("HOME", "/home/me")]));
        let attribution = attributor.build(&tree, &[], &services, &known, &HashMap::new());
        assert_eq!(
            attribution.for_dir(bin).service.map(|s| s.name.as_str()),
            Some("app.service")
        );
        assert!(attribution.for_dir(usr).service.is_none());
    }

    fn linux_tree() -> (ScanTree, HashMap<&'static str, DirId>) {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 1,
            ..BuildLimits::default()
        });
        let root = builder.add_root(Path::new("/"), "root");
        let usr = builder.add_dir(root, &units_from_str("usr"), DirFlags::empty());
        let bin = builder.add_dir(usr, &units_from_str("bin"), DirFlags::empty());
        let lib = builder.add_dir(usr, &units_from_str("lib"), DirFlags::empty());
        let sub = builder.add_dir(bin, &units_from_str("sub"), DirFlags::empty());
        for (dir, name, size) in [
            (bin, "ls", 900),
            (bin, "cat", 100),
            (lib, "libc.so.6", 500),
            (lib, "libz.so", 500),
        ] {
            builder.add_file(dir, &units_from_str(name), size, size, FileFlags::empty());
        }
        let tree = builder.finish();
        let ids = HashMap::from([("bin", bin), ("lib", lib), ("sub", sub)]);
        (tree, ids)
    }

    #[test]
    fn package_folders_need_a_clear_majority() {
        let (tree, ids) = linux_tree();
        let attributor = Attributor::with(PathStyle::Unix, None, None, Some("/home/me".into()));
        let queries = attributor.owner_queries(&tree);
        assert_eq!(queries.len(), 4);
        // Keyed by the query strings themselves, which use the host separator
        // when this runs off Linux.
        let package = |path: &str| match path.rsplit(['/', '\\']).next() {
            Some("ls" | "cat") => "coreutils",
            Some("libc.so.6") => "libc6",
            _ => "zlib1g",
        };
        let owners: HashMap<String, String> = queries
            .iter()
            .map(|path| (path.clone(), package(path).to_string()))
            .collect();
        let known = KnownLocations::for_env(&PathEnv::new(PathStyle::Unix, [("HOME", "/home/me")]));
        let attribution = attributor.build(&tree, &[], &[], &known, &owners);
        assert_eq!(
            attribution.for_dir(ids["bin"]).app.map(|a| a.name.as_str()),
            Some("coreutils")
        );
        assert_eq!(
            attribution.for_dir(ids["sub"]).app.map(|a| a.name.as_str()),
            Some("coreutils")
        );
        assert_eq!(
            attribution.for_dir(ids["lib"]).app.map(|a| a.name.as_str()),
            Some(SEVERAL_PACKAGES)
        );
        assert_eq!(sum(attribution.by_app()), tree.totals().alloc);
    }
}
