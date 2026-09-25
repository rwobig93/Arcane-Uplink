//! Durability of the webview's own `localStorage`, and a consented recovery
//! path when it has stopped being durable (item 14-19).
//!
//! **The defect this closes.** The UI's persisted preferences
//! (`ui/src/app/store/uiStore.ts` - theme, effects tier, sidebar, tray
//! confirmation) live in the webview's `localStorage`. On Windows that is a
//! LevelDB database inside the WebView2 profile. A LevelDB whose
//! write-ahead log has a CRC failure recovers by *truncating* at the bad
//! record on every open, and - because WebView2 opens it with
//! `reuse_logs=true` - then re-opens the same log appendable at its current
//! size. That leaves a permanent gap: every later write lands beyond it and
//! is dropped again at the next launch. A store this small never compacts
//! into an `.ldb`, which is the only thing that would retire the broken
//! log, so **it never self-heals**. The measured effect on a real profile
//! was the whole `arcane-uplink-ui-store` key frozen at a snapshot weeks
//! old, with every write since silently discarded, and the dropped-byte
//! count growing monotonically across launches (6490 -> 7051 -> 7357).
//!
//! The write path itself was measured correct and is not the problem: on a
//! healthy profile the same write survived an immediate `Stop-Process
//! -Force` 7 times out of 7. So this module does not try to make writes
//! more durable - it detects that they *are not* durable and says so.
//!
//! **Detection (cheap, direct, fail-safe).** LevelDB writes its own verdict
//! into the profile's `Local Storage/leveldb/LOG` on every affected open:
//!
//! ```text
//! (ignoring error) ...000003.log: dropping 6490 bytes; Corruption: checksum mismatch
//! ```
//!
//! [`WebviewStorage`] reads that file (and the previous generation,
//! `LOG.old`) once at startup and looks for LevelDB's `Corruption:` status
//! prefix. That is immediate - it fires on the very launch the fault is
//! present - and needs no sentinel round-trip, no extra `localStorage`
//! writer and therefore no extra `storage` events in the widget windows
//! (which use that event as their live theme channel, see
//! `ui/src/features/widgets/hooks/useSharedUiStore.ts`).
//!
//! The cost is a coupling to LevelDB's log text and to WebView2's profile
//! layout. Both **fail safe**: if either ever changes, the file or the line
//! simply stops matching, [`Durability::Unknown`] is reported, the UI stays
//! silent and recovery can never run. There is no path from a layout change
//! to destroyed user data. The same property makes this a no-op on Linux,
//! where WebKitGTK does not back `localStorage` with LevelDB at all.
//!
//! **Recovery is deferred and consented, never automatic.** Moving the
//! store aside discards real user preferences, so it only happens when the
//! user asks for it in the UI. WebView2 holds the profile open for the life
//! of the process, so the move cannot happen in place either: the request
//! is recorded in [`MARKER_FILE_NAME`] and applied by the *next* startup,
//! before the first webview exists (see `lib.rs`, which constructs this
//! ahead of `tauri::Builder::build`). The move only runs while the store is
//! still positively detected as corrupt, so a stale request cannot wipe a
//! healthy store, and nothing is ever deleted - `Local Storage` is renamed
//! to `Local Storage.unreadable-<UTC timestamp>` beside itself, the same
//! "move it aside rather than fail" convention `tray_settings.rs` and
//! `widgets/config.rs` already use for an unparseable JSON file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Deserializer, Serialize};
use tauri::State;

use crate::hostlog::host_log;

/// Host-owned record of a pending reset, kept beside the profile it
/// describes rather than in the app config dir: this has to be readable
/// before `tauri::Builder::build` runs, so Tauri's path resolver does not
/// exist yet.
pub const MARKER_FILE_NAME: &str = "webview-storage.json";
/// Schema version of [`MARKER_FILE_NAME`].
pub const MARKER_VERSION: u32 = 1;

/// WebView2's user-data folder inside the app's local data dir. Tauri does
/// not override the default, so this is the same name wry passes to
/// `CreateCoreWebView2EnvironmentWithOptions`.
const WEBVIEW_DIR: &str = "EBWebView";
/// The per-origin DOM storage database inside a WebView2 profile.
const LOCAL_STORAGE_DIR: &str = "Local Storage";
/// LevelDB's own directory inside [`LOCAL_STORAGE_DIR`].
const LEVELDB_DIR: &str = "leveldb";
/// LevelDB's info log and the generation it rolled to on this open. Both
/// are read because the current launch may or may not have re-opened the
/// database yet by the time this runs; with a permanent fault both say the
/// same thing, and after a successful recovery neither exists.
const LEVELDB_LOG_FILES: &[&str] = &["LOG", "LOG.old"];
/// Prefix LevelDB's `Status::ToString` uses for a corruption status - what
/// the info log line ends with.
const CORRUPTION_MARKER: &str = "Corruption:";
/// Upper bound on the detail line carried to the host log and the UI.
const MAX_DETAIL_CHARS: usize = 300;
/// How many name collisions to step past when moving a store aside.
const MAX_ASIDE_ATTEMPTS: u32 = 100;

/// Whether this launch's `localStorage` writes will still be there next
/// launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Durability {
    /// A LevelDB info log was found and reported no corruption.
    Durable,
    /// LevelDB reported a corruption on this store - writes are being
    /// dropped at every launch.
    NotDurable,
    /// Nothing could be inspected: no profile yet (first launch), a
    /// non-WebView2 engine (Linux/WebKitGTK), or an unreadable directory.
    /// Deliberately **not** reported as healthy, and never acted on.
    Unknown,
}

/// Why a reset was requested - the corruption-recovery flow or a deliberate
/// user gesture. The two are wired to different guards in
/// [`WebviewStorage::apply_requested_reset`]: `Corrupt` only ever moves a
/// store that still reads [`Durability::NotDurable`]; `UserRequested` moves
/// unconditionally, because the user's intent *is* to clear a store that
/// reads fine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResetReason {
    /// The automatic corruption-recovery path (item 14-19). Guarded: only
    /// applied while the store still reads not-durable.
    Corrupt,
    /// An explicit "clear cache" gesture from the user. Unguarded: applied
    /// regardless of durability, because that is the point of the gesture.
    UserRequested,
}

impl Default for ResetReason {
    /// The safe interpretation: a marker written before this field existed,
    /// or one this build cannot parse, must never be read as the unguarded
    /// path.
    fn default() -> Self {
        Self::Corrupt
    }
}

/// What the frontend renders, and the only thing either command returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiStorageHealth {
    pub durability: Durability,
    /// The LevelDB line that proves [`Durability::NotDurable`], trimmed and
    /// truncated. `None` in every other case - never a fabricated value.
    pub detail: Option<String>,
    /// The `Local Storage` directory that was inspected, `None` when none
    /// could be resolved.
    pub store_path: Option<String>,
    /// The user has asked for a reset; the next startup will apply it.
    pub reset_pending: bool,
    /// *This* launch started by moving a corrupt store aside. Derived in
    /// process, so the notice cannot be lost to the very bug it reports.
    pub reset_applied: bool,
    /// Where the corrupt store was moved, when `reset_applied`.
    pub moved_to: Option<String>,
    /// Why the pending or just-applied reset was requested, so the UI can
    /// word it correctly. `None` when no reset is pending or was just
    /// applied.
    pub reset_reason: Option<ResetReason>,
}

/// The persisted half of [`WebviewStorage`] - one consume-once flag.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Marker {
    #[serde(default = "default_marker_version")]
    version: u32,
    #[serde(default)]
    reset_requested: bool,
    /// Absent (a marker written before this field existed) or unrecognised
    /// (a marker written by a newer or different build) both default to
    /// [`ResetReason::Corrupt`] - the guarded interpretation - rather than
    /// failing the whole marker and losing `reset_requested`.
    #[serde(default, deserialize_with = "deserialize_reset_reason")]
    reason: ResetReason,
}

impl Default for Marker {
    fn default() -> Self {
        Self {
            version: MARKER_VERSION,
            reset_requested: false,
            reason: ResetReason::default(),
        }
    }
}

fn default_marker_version() -> u32 {
    MARKER_VERSION
}

/// Reads the `reason` field leniently: anything other than a recognised
/// string (including a value of the wrong JSON type, or an unrecognised
/// string) becomes [`ResetReason::Corrupt`] rather than an error that would
/// fail the whole marker's deserialisation.
fn deserialize_reset_reason<'de, D>(deserializer: D) -> Result<ResetReason, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer).unwrap_or_default();
    Ok(match raw.as_deref() {
        Some("userRequested") => ResetReason::UserRequested,
        _ => ResetReason::Corrupt,
    })
}

/// Everything the launch learned about the store, fixed at construction.
///
/// It is a snapshot on purpose: re-reading LevelDB's info log while
/// WebView2 has the profile open would answer a different question (the
/// running database's state) than the one the UI asks - "were my writes
/// durable when this launch started" - and would race the file WebView2
/// rolls on open.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    durability: Durability,
    detail: Option<String>,
    store_path: Option<PathBuf>,
    reset_pending: bool,
    reset_applied: bool,
    moved_to: Option<PathBuf>,
    /// Why the reset reflected by `reset_pending`/`reset_applied` was
    /// requested. `None` when neither is set.
    reset_reason: Option<ResetReason>,
}

/// Inspects the webview profile's `localStorage` once at startup, applies a
/// previously-requested reset, and answers the two Tauri commands.
///
/// Construct exactly once, from `lib.rs`, **before**
/// `tauri::Builder::build`.
pub struct WebviewStorage {
    /// The app's local data dir (`<local data>/<identifier>`), which is
    /// what WebView2's user-data folder and the marker file sit in. `None`
    /// when the platform's base directory variable is unset.
    root: Option<PathBuf>,
    snapshot: Mutex<Snapshot>,
}

impl WebviewStorage {
    /// Resolves the profile, applies any pending reset and probes the
    /// store. Must be called before the first webview is created: once
    /// WebView2 has opened the profile the directory cannot be renamed.
    ///
    /// Never fails - a host that cannot resolve its own profile reports
    /// [`Durability::Unknown`] and stays silent.
    pub fn open_before_first_webview(identifier: &str) -> Self {
        Self::in_root(Self::app_local_data_dir(identifier))
    }

    /// Same as [`Self::open_before_first_webview`], over an explicit root -
    /// the seam the tests drive, and the reason none of them needs a Tauri
    /// runtime or the real profile.
    pub(crate) fn in_root(root: Option<PathBuf>) -> Self {
        let mut snapshot = Snapshot {
            durability: Durability::Unknown,
            detail: None,
            store_path: None,
            reset_pending: false,
            reset_applied: false,
            moved_to: None,
            reset_reason: None,
        };

        if let Some(root) = root.as_deref() {
            let marker = Self::read_marker(&Self::marker_path_in(root));
            Probe::run(root).write_into(&mut snapshot);

            if marker.reset_requested {
                Self::apply_requested_reset(root, marker.reason, &mut snapshot);
            } else if snapshot.durability == Durability::NotDurable {
                host_log!(
                    "webview-storage: {} is not durable - UI preferences will not persist \
                     this launch ({})",
                    Self::display(snapshot.store_path.as_deref()),
                    snapshot.detail.as_deref().unwrap_or("-")
                );
            }
        }

        Self {
            root,
            snapshot: Mutex::new(snapshot),
        }
    }

    /// Consumes the pending request. For [`ResetReason::Corrupt`] the move
    /// only runs while the store is *still* corrupt, so a request left
    /// behind by a launch that never reached this point cannot destroy a
    /// store that reads fine. [`ResetReason::UserRequested`] has no such
    /// guard: the user's intent is to clear a store that reads fine, so it
    /// moves aside unconditionally.
    fn apply_requested_reset(root: &Path, reason: ResetReason, snapshot: &mut Snapshot) {
        if reason == ResetReason::Corrupt && snapshot.durability != Durability::NotDurable {
            host_log!(
                "webview-storage: a corruption reset was requested but the store reads {:?} \
                 now - nothing moved, request cleared",
                snapshot.durability
            );
            Self::clear_request(root, "a no-op reset");
            return;
        }

        let Some(store_path) = snapshot.store_path.clone() else {
            Self::clear_request(root, "a reset with no resolved store");
            return;
        };

        match Self::move_aside(&store_path) {
            Ok(aside) => {
                host_log!(
                    "webview-storage: {} reset requested ({reason:?}); moved to {} - local \
                     UI preferences were reset",
                    store_path.display(),
                    aside.display()
                );
                snapshot.reset_applied = true;
                snapshot.reset_reason = Some(reason);
                snapshot.moved_to = Some(aside);
                // The store is gone until WebView2 recreates it, so re-probe
                // rather than keep reporting the fault that was just fixed.
                Probe::run(root).write_into(snapshot);
                Self::clear_request(root, "a completed reset");
            }
            Err(err) => {
                // Keep the request: a locked directory is usually transient,
                // and the banner stays up either way.
                host_log!(
                    "webview-storage: moving {} aside failed ({err}) - the reset request \
                     stands and will be retried next launch",
                    store_path.display()
                );
                snapshot.reset_pending = true;
                snapshot.reset_reason = Some(reason);
            }
        }
    }

    fn clear_request(root: &Path, outcome: &str) {
        if let Err(err) = Self::write_marker(&Self::marker_path_in(root), Marker::default()) {
            host_log!("webview-storage: clearing the reset request failed ({err}) after {outcome}");
        }
    }

    /// This launch's verdict.
    pub fn health(&self) -> UiStorageHealth {
        let snapshot = self.snapshot();
        UiStorageHealth {
            durability: snapshot.durability,
            detail: snapshot.detail.clone(),
            store_path: snapshot.store_path.as_deref().map(path_string),
            reset_pending: snapshot.reset_pending,
            reset_applied: snapshot.reset_applied,
            moved_to: snapshot.moved_to.as_deref().map(path_string),
            reset_reason: snapshot.reset_reason,
        }
    }

    /// Records the user's explicit request to rebuild the preference store
    /// at the next startup, for the given [`ResetReason`]. Writing the flag
    /// is all this does - see the module doc for why the move itself cannot
    /// happen now.
    pub fn request_reset_reason(&self, reason: ResetReason) -> UiStorageHealth {
        if let Some(root) = self.root.as_deref() {
            let marker = Marker {
                version: MARKER_VERSION,
                reset_requested: true,
                reason,
            };
            match Self::write_marker(&Self::marker_path_in(root), marker) {
                Ok(()) => {
                    host_log!(
                        "webview-storage: user requested a preference-store reset ({reason:?}); \
                         it will be applied at the next startup"
                    );
                    let mut snapshot = self.snapshot_locked();
                    snapshot.reset_pending = true;
                    snapshot.reset_reason = Some(reason);
                }
                Err(err) => host_log!("webview-storage: recording the reset request failed: {err}"),
            }
        } else {
            host_log!("webview-storage: a reset was requested but no profile could be resolved");
        }
        self.health()
    }

    /// `<local data>/<identifier>`, matching Tauri's own
    /// `app_local_data_dir` on both platforms. Resolved from the
    /// environment rather than the path resolver because this runs before
    /// the `App` exists - same idiom as `hostlog.rs`.
    fn app_local_data_dir(identifier: &str) -> Option<PathBuf> {
        let base = if cfg!(windows) {
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|home| PathBuf::from(home).join(".local").join("share"))
                })
        };
        base.map(|base| base.join(identifier))
    }

    fn marker_path_in(root: &Path) -> PathBuf {
        root.join(MARKER_FILE_NAME)
    }

    /// Missing file means "nothing requested"; an unparseable one is moved
    /// aside rather than failing startup (`tray_settings.rs` convention).
    fn read_marker(path: &Path) -> Marker {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Marker::default(),
            Err(err) => {
                host_log!("webview-storage: cannot read {}: {err}", path.display());
                return Marker::default();
            }
        };
        match serde_json::from_str::<Marker>(&text) {
            Ok(marker) => marker,
            Err(err) => {
                let aside = path.with_extension("json.bad");
                host_log!(
                    "webview-storage: {} is not valid ({err}); moved to {} and reset",
                    path.display(),
                    aside.display()
                );
                let _ = fs::rename(path, aside);
                Marker::default()
            }
        }
    }

    /// Staged through a temp file, so a crash mid-write cannot leave a
    /// truncated marker behind.
    fn write_marker(path: &Path, marker: Marker) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(&marker).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)
    }

    /// Renames `dir` to a timestamped sibling. Never deletes: the user's
    /// preferences stay on disk, recoverable by hand.
    fn move_aside(dir: &Path) -> io::Result<PathBuf> {
        let parent = dir
            .parent()
            .ok_or_else(|| io::Error::other("the store has no parent directory"))?;
        let name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(LOCAL_STORAGE_DIR);
        let stamp = utc_stamp();
        for attempt in 0..MAX_ASIDE_ATTEMPTS {
            let suffix = if attempt == 0 {
                String::new()
            } else {
                format!("-{attempt}")
            };
            let aside = parent.join(format!("{name}.unreadable-{stamp}{suffix}"));
            if aside.exists() {
                continue;
            }
            fs::rename(dir, &aside)?;
            return Ok(aside);
        }
        Err(io::Error::other(
            "every timestamped name for the moved-aside store was already taken",
        ))
    }

    fn snapshot(&self) -> Snapshot {
        self.snapshot_locked().clone()
    }

    fn snapshot_locked(&self) -> std::sync::MutexGuard<'_, Snapshot> {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn display(path: Option<&Path>) -> String {
        path.map(path_string).unwrap_or_else(|| "-".to_string())
    }
}

/// One read-only pass over a profile root.
struct Probe {
    durability: Durability,
    detail: Option<String>,
    store_path: Option<PathBuf>,
}

impl Probe {
    /// Inspects every `Local Storage` directory under the WebView2
    /// user-data folder. A corrupt one wins over a healthy one, so a second
    /// profile cannot hide the fault; with no profile at all the answer is
    /// [`Durability::Unknown`], never "healthy".
    fn run(root: &Path) -> Self {
        let mut first_healthy = None;
        for store in Self::local_storage_dirs(root) {
            match Self::inspect(&store) {
                (Durability::NotDurable, detail) => {
                    return Self {
                        durability: Durability::NotDurable,
                        detail,
                        store_path: Some(store),
                    }
                }
                (Durability::Durable, _) if first_healthy.is_none() => {
                    first_healthy = Some(store);
                }
                _ => {}
            }
        }
        match first_healthy {
            Some(store) => Self {
                durability: Durability::Durable,
                detail: None,
                store_path: Some(store),
            },
            None => Self {
                durability: Durability::Unknown,
                detail: None,
                store_path: None,
            },
        }
    }

    fn write_into(self, snapshot: &mut Snapshot) {
        snapshot.durability = self.durability;
        snapshot.detail = self.detail;
        snapshot.store_path = self.store_path;
    }

    /// `<root>/EBWebView/<profile>/Local Storage` for every profile that
    /// has one, sorted so the answer is deterministic. The profile name is
    /// discovered rather than assumed, so a non-`Default` profile is
    /// covered too.
    fn local_storage_dirs(root: &Path) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(root.join(WEBVIEW_DIR)) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path().join(LOCAL_STORAGE_DIR))
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();
        dirs
    }

    /// Reads LevelDB's own verdict out of the info logs. Lossy UTF-8 on
    /// purpose: a log this cannot decode must not be mistaken for a healthy
    /// one, and the only thing being looked for is ASCII.
    fn inspect(store: &Path) -> (Durability, Option<String>) {
        let leveldb = store.join(LEVELDB_DIR);
        let mut saw_log = false;
        for name in LEVELDB_LOG_FILES {
            let Ok(bytes) = fs::read(leveldb.join(name)) else {
                continue;
            };
            saw_log = true;
            let text = String::from_utf8_lossy(&bytes);
            if let Some(line) = corruption_line(&text) {
                return (Durability::NotDurable, Some(line));
            }
        }
        if saw_log {
            (Durability::Durable, None)
        } else {
            (Durability::Unknown, None)
        }
    }
}

/// The first LevelDB info-log line reporting a corruption, trimmed and
/// capped. Kept a plain function of its input so the signature this whole
/// feature rests on is provable without any filesystem at all.
fn corruption_line(log_text: &str) -> Option<String> {
    log_text
        .lines()
        .map(str::trim)
        .find(|line| line.contains(CORRUPTION_MARKER))
        .map(|line| {
            if line.chars().count() <= MAX_DETAIL_CHARS {
                line.to_string()
            } else {
                let head: String = line.chars().take(MAX_DETAIL_CHARS).collect();
                format!("{head}...")
            }
        })
}

/// `yyyymmdd-hhmmss` in UTC - filename-safe (no colons) and sortable.
fn utc_stamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

fn path_string(path: &Path) -> String {
    path.display().to_string()
}

/// Whether this launch's UI preferences will survive a restart, and how to
/// recover if they will not. Main window only - see
/// `capabilities/default.json`; a widget window has no business rebuilding
/// the shared profile.
#[tauri::command]
pub fn ui_storage_health(state: State<'_, WebviewStorage>) -> UiStorageHealth {
    state.health()
}

/// Records an explicit request to rebuild the preference store at the next
/// startup, for the given [`ResetReason`]. Destructive to local preferences,
/// so it is only ever reached from an explicit user gesture (the banner's
/// button for `corrupt`, the Settings "Clear cache" action for
/// `userRequested`).
#[tauri::command]
pub fn ui_storage_request_reset(
    state: State<'_, WebviewStorage>,
    reason: ResetReason,
) -> UiStorageHealth {
    state.request_reset_reason(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real line this whole detector rests on, captured verbatim from
    /// the 2026-09-23 reproduction profile with the user's path replaced.
    /// Kept exact - matching `Corruption:` inside it is the contract.
    const REAL_CORRUPTION_LINE: &str = concat!(
        r"2026/09/23-22:09:17.743 43d0 (ignoring error) ",
        r"C:\Users\example\AppData\Local\dev.arcaneuplink.app",
        r"\EBWebView\Default\Local Storage\leveldb/000003.log: ",
        "dropping 6490 bytes; Corruption: checksum mismatch"
    );

    /// The same profile's log without the corruption line - what a healthy
    /// WebView2 open writes.
    const HEALTHY_LOG: &str = "2026/09/23-18:48:14.057 7258 Reusing MANIFEST \
         .../Local Storage/leveldb/MANIFEST-000001\n\
         2026/09/23-18:48:14.058 7258 Recovering log #3\n\
         2026/09/23-18:48:14.060 7258 Reusing old log .../000003.log\n";

    /// Scratch dirs live under the workspace `target/` (repo rule).
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch/uplink-ui-webview-storage")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Builds `<root>/EBWebView/Default/Local Storage/leveldb/LOG` with the
    /// given contents, plus a stand-in for the real data so "moved aside,
    /// not deleted" is checkable.
    fn seed_profile(root: &Path, log: &str) -> PathBuf {
        let store = root
            .join(WEBVIEW_DIR)
            .join("Default")
            .join(LOCAL_STORAGE_DIR);
        let leveldb = store.join(LEVELDB_DIR);
        fs::create_dir_all(&leveldb).unwrap();
        fs::write(leveldb.join("LOG"), log).unwrap();
        fs::write(leveldb.join("000003.log"), b"user preferences").unwrap();
        store
    }

    fn corrupt_log() -> String {
        format!("{REAL_CORRUPTION_LINE}\n")
    }

    #[test]
    fn leveldbs_own_corruption_line_is_the_signal() {
        assert_eq!(
            corruption_line(&format!("first line\n{REAL_CORRUPTION_LINE}\n")).as_deref(),
            Some(REAL_CORRUPTION_LINE)
        );
        assert_eq!(corruption_line(HEALTHY_LOG), None);
        assert_eq!(corruption_line(""), None);
    }

    #[test]
    fn an_overlong_detail_line_is_capped() {
        let line = format!("Corruption: {}", "x".repeat(MAX_DETAIL_CHARS * 2));
        let detail = corruption_line(&line).expect("a corruption line");
        assert_eq!(detail.chars().count(), MAX_DETAIL_CHARS + 3);
        assert!(detail.ends_with("..."));
    }

    #[test]
    fn a_healthy_profile_does_not_trip_the_detector() {
        let root = scratch_dir("healthy");
        seed_profile(&root, HEALTHY_LOG);

        let health = WebviewStorage::in_root(Some(root)).health();
        assert_eq!(health.durability, Durability::Durable);
        assert_eq!(health.detail, None);
        assert!(!health.reset_pending);
        assert!(!health.reset_applied);
    }

    #[test]
    fn a_corrupt_profile_is_detected_and_carries_the_proving_line() {
        let root = scratch_dir("corrupt");
        let store = seed_profile(&root, &corrupt_log());

        let health = WebviewStorage::in_root(Some(root)).health();
        assert_eq!(health.durability, Durability::NotDurable);
        assert_eq!(health.detail.as_deref(), Some(REAL_CORRUPTION_LINE));
        assert_eq!(health.store_path, Some(path_string(&store)));
    }

    /// The current launch rolls `LOG` to `LOG.old` when it re-opens the
    /// database, so the evidence can be in either file depending on when
    /// this runs relative to the webview.
    #[test]
    fn corruption_recorded_only_in_the_previous_generation_still_counts() {
        let root = scratch_dir("log-old");
        let store = seed_profile(&root, HEALTHY_LOG);
        fs::write(store.join(LEVELDB_DIR).join("LOG.old"), corrupt_log()).unwrap();

        assert_eq!(
            WebviewStorage::in_root(Some(root)).health().durability,
            Durability::NotDurable
        );
    }

    #[test]
    fn a_missing_profile_is_unknown_never_healthy() {
        let root = scratch_dir("no-profile");
        let health = WebviewStorage::in_root(Some(root)).health();
        assert_eq!(health.durability, Durability::Unknown);
        assert_eq!(health.detail, None);
        assert_eq!(health.store_path, None);
    }

    #[test]
    fn an_unresolvable_root_is_unknown_and_inert() {
        let storage = WebviewStorage::in_root(None);
        assert_eq!(storage.health().durability, Durability::Unknown);
        // Asking for a reset with nowhere to record it must not pretend to
        // have scheduled one.
        assert!(
            !storage
                .request_reset_reason(ResetReason::Corrupt)
                .reset_pending
        );
    }

    #[test]
    fn a_reset_is_only_scheduled_never_applied_in_the_launch_that_asks() {
        let root = scratch_dir("request");
        let store = seed_profile(&root, &corrupt_log());

        let health =
            WebviewStorage::in_root(Some(root.clone())).request_reset_reason(ResetReason::Corrupt);
        assert!(health.reset_pending);
        assert!(!health.reset_applied);
        assert!(store.is_dir(), "the store must still be there this launch");
        assert!(root.join(MARKER_FILE_NAME).is_file());
    }

    #[test]
    fn the_next_startup_moves_a_still_corrupt_store_aside_and_never_deletes_it() {
        let root = scratch_dir("recover");
        let store = seed_profile(&root, &corrupt_log());
        WebviewStorage::in_root(Some(root.clone())).request_reset_reason(ResetReason::Corrupt);

        let health = WebviewStorage::in_root(Some(root.clone())).health();
        assert!(health.reset_applied);
        assert!(!health.reset_pending);
        assert!(!store.is_dir(), "the corrupt store must have been moved");
        assert_eq!(health.durability, Durability::Unknown);

        let moved = PathBuf::from(health.moved_to.expect("a moved-aside path"));
        assert!(moved.is_dir(), "the user's data must still exist");
        assert_eq!(
            fs::read(moved.join(LEVELDB_DIR).join("000003.log")).unwrap(),
            b"user preferences"
        );
    }

    #[test]
    fn the_reset_notice_is_shown_once_and_not_on_the_launch_after_it() {
        let root = scratch_dir("once");
        seed_profile(&root, &corrupt_log());
        WebviewStorage::in_root(Some(root.clone())).request_reset_reason(ResetReason::Corrupt);

        assert!(
            WebviewStorage::in_root(Some(root.clone()))
                .health()
                .reset_applied
        );
        // WebView2 rebuilds the store; the launch after that says nothing.
        seed_profile(&root, HEALTHY_LOG);
        let later = WebviewStorage::in_root(Some(root)).health();
        assert!(!later.reset_applied);
        assert!(!later.reset_pending);
        assert_eq!(later.durability, Durability::Durable);
    }

    /// The safety property that makes a deferred reset acceptable: the
    /// request alone is not enough, the store must still be provably bad.
    #[test]
    fn a_stale_reset_request_never_wipes_a_store_that_reads_fine() {
        let root = scratch_dir("stale-request");
        let store = seed_profile(&root, HEALTHY_LOG);
        WebviewStorage::in_root(Some(root.clone())).request_reset_reason(ResetReason::Corrupt);

        let health = WebviewStorage::in_root(Some(root.clone())).health();
        assert!(!health.reset_applied);
        assert!(!health.reset_pending, "the stale request must be cleared");
        assert!(store.is_dir(), "a readable store must never be moved");
        assert!(fs::read_to_string(root.join(MARKER_FILE_NAME))
            .unwrap()
            .contains("false"));
    }

    #[test]
    fn an_unparseable_marker_is_moved_aside_instead_of_failing_startup() {
        let root = scratch_dir("bad-marker");
        let store = seed_profile(&root, &corrupt_log());
        fs::write(root.join(MARKER_FILE_NAME), "{ not json").unwrap();

        let health = WebviewStorage::in_root(Some(root.clone())).health();
        assert_eq!(health.durability, Durability::NotDurable);
        assert!(!health.reset_applied);
        assert!(store.is_dir());
        assert!(root.join("webview-storage.json.bad").is_file());
    }

    #[test]
    fn unknown_marker_fields_are_tolerated() {
        let root = scratch_dir("forward-compat");
        seed_profile(&root, &corrupt_log());
        let marker = "{ \"resetRequested\": true, \"somethingNewer\": 42 }";
        fs::write(root.join(MARKER_FILE_NAME), marker).unwrap();

        assert!(WebviewStorage::in_root(Some(root)).health().reset_applied);
    }

    #[test]
    fn a_corrupt_profile_wins_over_a_healthy_sibling_profile() {
        let root = scratch_dir("two-profiles");
        seed_profile(&root, HEALTHY_LOG);
        let second = root
            .join(WEBVIEW_DIR)
            .join("Profile 2")
            .join(LOCAL_STORAGE_DIR)
            .join(LEVELDB_DIR);
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("LOG"), corrupt_log()).unwrap();

        assert_eq!(
            WebviewStorage::in_root(Some(root)).health().durability,
            Durability::NotDurable
        );
    }

    #[test]
    fn the_health_payload_serialises_to_the_shape_the_frontend_mirrors() {
        let root = scratch_dir("payload");
        seed_profile(&root, &corrupt_log());
        let json =
            serde_json::to_value(WebviewStorage::in_root(Some(root)).health()).expect("serialise");
        assert_eq!(json["durability"], "notDurable");
        assert_eq!(json["resetPending"], false);
        assert_eq!(json["resetApplied"], false);
        assert!(json["movedTo"].is_null(), "unknown is null, never a value");
        assert!(json["storePath"].as_str().is_some());
        assert!(json["detail"]
            .as_str()
            .expect("a detail line")
            .contains("Corruption:"));
    }

    /// The counterpart to `a_stale_reset_request_never_wipes_a_store_that_reads_fine`:
    /// an explicit `UserRequested` reset has no durability guard at all, so it
    /// must move aside a store that reads perfectly healthy.
    #[test]
    fn an_explicit_user_requested_reset_moves_aside_a_store_that_reads_healthy() {
        let root = scratch_dir("user-requested");
        let store = seed_profile(&root, HEALTHY_LOG);

        let health = WebviewStorage::in_root(Some(root.clone()))
            .request_reset_reason(ResetReason::UserRequested);
        assert!(health.reset_pending);
        assert!(store.is_dir(), "the store must still be there this launch");

        let health = WebviewStorage::in_root(Some(root.clone())).health();
        assert!(health.reset_applied);
        assert!(!health.reset_pending);
        assert_eq!(health.reset_reason, Some(ResetReason::UserRequested));
        assert!(
            !store.is_dir(),
            "the healthy store must have been moved aside"
        );

        let moved = PathBuf::from(health.moved_to.expect("a moved-aside path"));
        assert!(moved.is_dir(), "the user's data must still exist");
        assert_eq!(
            fs::read(moved.join(LEVELDB_DIR).join("000003.log")).unwrap(),
            b"user preferences"
        );
    }

    /// A marker written before the `reason` field existed (any real v1
    /// marker on disk today) must keep behaving exactly as it does now: the
    /// safe, guarded `Corrupt` interpretation, never the unguarded one.
    #[test]
    fn a_marker_with_no_reason_field_defaults_to_corrupt_and_stays_guarded() {
        let root = scratch_dir("no-reason-field");
        let store = seed_profile(&root, HEALTHY_LOG);
        fs::write(
            root.join(MARKER_FILE_NAME),
            r#"{"version":1,"resetRequested":true}"#,
        )
        .unwrap();

        let health = WebviewStorage::in_root(Some(root.clone())).health();
        assert!(!health.reset_applied);
        assert!(!health.reset_pending, "the stale request must be cleared");
        assert!(store.is_dir(), "a readable store must never be moved");
    }

    /// A `reason` this build does not recognise (a newer or different
    /// writer) must fall back to `Corrupt`, not be rejected in a way that
    /// escalates into an unguarded wipe.
    #[test]
    fn a_marker_with_an_unknown_reason_string_is_treated_as_corrupt() {
        let root = scratch_dir("unknown-reason");
        let store = seed_profile(&root, HEALTHY_LOG);
        fs::write(
            root.join(MARKER_FILE_NAME),
            r#"{"version":1,"resetRequested":true,"reason":"somethingNewer"}"#,
        )
        .unwrap();

        let health = WebviewStorage::in_root(Some(root.clone())).health();
        assert!(!health.reset_applied);
        assert!(!health.reset_pending, "the stale request must be cleared");
        assert!(store.is_dir(), "a readable store must never be moved");
    }

    /// The new field round-trips through both wire formats it lives on: the
    /// persisted marker JSON, and `UiStorageHealth`'s serialized shape.
    #[test]
    fn the_reset_reason_round_trips_through_the_marker_and_ui_storage_health() {
        let root = scratch_dir("reason-round-trip");
        seed_profile(&root, &corrupt_log());

        let health = WebviewStorage::in_root(Some(root.clone()))
            .request_reset_reason(ResetReason::UserRequested);
        assert_eq!(health.reset_reason, Some(ResetReason::UserRequested));
        assert_eq!(
            serde_json::to_value(&health).expect("serialise")["resetReason"],
            "userRequested"
        );

        let marker_text = fs::read_to_string(root.join(MARKER_FILE_NAME)).unwrap();
        assert!(marker_text.contains(r#""reason": "userRequested""#));

        let applied = WebviewStorage::in_root(Some(root)).health();
        assert!(applied.reset_applied);
        assert_eq!(applied.reset_reason, Some(ResetReason::UserRequested));
        assert_eq!(
            serde_json::to_value(&applied).expect("serialise")["resetReason"],
            "userRequested"
        );
    }
}
