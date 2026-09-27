//! What each window label may invoke, checked against the *resolved* ACL.
//!
//! These tests do not re-implement Tauri's matching: they load the ACL
//! artifacts `build.rs` generated for this very build
//! (`gen/schemas/{acl-manifests,capabilities}.json`), resolve them exactly as
//! the runtime does and ask the real [`RuntimeAuthority`] the same question
//! `Webview::on_message` asks before dispatching an `invoke`.
//!
//! Coverage is not limited to app (non-plugin) commands:
//! [`widget_windows_only_get_the_widget_plugin_surface`] asks the same
//! resolved authority about every `core:window`/`core:event` command, so any
//! over-grant that would let a `widget-*` window reach one - whether from
//! `widgets.json` itself, or from a wholly new capability file whose
//! `windows` glob happens to match `widget-*` - is caught here even though
//! `src/widgets/scope.rs`'s check only ever reads the two known capability
//! files' raw JSON.
//!
//! Revert check: drop the `app_manifest(...)` from `build.rs` and the build
//! fails outright (the `allow-…` permissions the capabilities name no longer
//! exist); remove those permissions too and `has_app_acl` goes false, which
//! `app_command_acl_is_enforced` catches.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tauri::ipc::{Origin, RuntimeAuthority};
use tauri::utils::acl::capability::Capability;
use tauri::utils::acl::manifest::Manifest;
use tauri::utils::acl::resolved::Resolved;
use tauri::utils::platform::Target;
use uplink_ui_lib::commands::APP_COMMANDS;

/// Commands a `widget-*` window is meant to reach: its own config and the
/// shared snapshot feed. The pillar commands are deliberately absent - a
/// widget window never talks to the agent, it only listens to the host-owned
/// `widgets://feed` broadcast (`src/widgets/broadcast.rs`), whose history seed
/// the host fetches on its behalf (`src/widgets/seed.rs`). Kept sorted, to
/// match [`CommandAcl::allowed_commands`].
const WIDGET_COMMANDS: &[&str] = &["widget_get", "widgets_feed_latest"];

/// Main-window-only commands worth naming explicitly: the security bug this
/// suite guards (item 8-5) was widget windows being able to call these.
/// `pillar_unsubscribe` is among them because subscription ids are global and
/// unchecked, so a widget holding it could cancel the main window's streams.
const MAIN_ONLY_COMMANDS: &[&str] = &[
    "pillar_request",
    "pillar_subscribe",
    "current_location",
    "set_close_to_tray_enabled",
    "agent_set_log_level",
    "widgets_add",
    "widgets_remove",
    "widgets_set_settings",
    "pillar_unsubscribe",
    // Item 14-19: rebuilding the shared WebView2 preference store is a
    // destructive, main-window-only gesture. A widget window shares that
    // profile and must have no way to wipe it, or to inspect it.
    "ui_storage_health",
    "ui_storage_request_reset",
    // Item 19-8: raises a UAC prompt and, once approved, performs an
    // egress-capable `Configure` command with an elevated token. See
    // `only_the_main_window_can_raise_an_elevation_prompt` for why this one
    // matters more than the rest of the list.
    "elevated_pillar_request",
];

const MAIN_LABEL: &str = "main";
const WIDGET_LABEL: &str = "widget-abc";

/// The plugin keys `widgets.json` may grant permissions from - kept in sync
/// with `src/widgets/scope.rs::ALLOWED_WIDGET_CORE_PERMISSIONS`'s prefixes.
/// `scope.rs` proves the raw JSON of the two known capability files only
/// ever names permissions under these plugins; the check below proves the
/// *resolved* ACL grants nothing beyond [`WIDGET_ALLOWED_PLUGIN_COMMANDS`]
/// for those plugins, so a stray third capability file (or a
/// `core:window:default`/wildcard grant hiding in either known file) that
/// widens a widget window's reach is caught too.
const WIDGET_PLUGIN_KEYS: &[&str] = &["core:window", "core:event"];

/// Exactly the `core:window`/`core:event` commands a widget window may
/// invoke, sorted - the `plugin:<name>|<command>` form of
/// `src/widgets/scope.rs::ALLOWED_WIDGET_CORE_PERMISSIONS`.
/// `widget_capability_is_least_privilege` (`scope.rs`) proves `widgets.json`
/// itself never names a permission outside that list; this proves the same
/// bound against the *resolved* ACL `RuntimeAuthority` actually enforces, so
/// it also catches a permission reaching a `widget-*` window through some
/// other capability file `scope.rs` never reads, or a `core:window:default`
/// grant that would resolve to many more commands than any explicit
/// `allow-…` entry names.
const WIDGET_ALLOWED_PLUGIN_COMMANDS: &[&str] = &[
    "plugin:event|listen",
    "plugin:event|unlisten",
    "plugin:window|close",
    "plugin:window|current_monitor",
    "plugin:window|outer_position",
    "plugin:window|outer_size",
    "plugin:window|set_min_size",
    "plugin:window|set_position",
    "plugin:window|set_size",
    "plugin:window|start_dragging",
    "plugin:window|start_resize_dragging",
];

/// The app's access control list as the running app resolves it.
struct CommandAcl {
    authority: RuntimeAuthority,
    /// Tauri only checks app (non-plugin) commands when this is set; it is
    /// set by `build.rs` declaring an `AppManifest`.
    has_app_acl: bool,
    /// Every `plugin:<name>|<command>` identifier [`WIDGET_PLUGIN_KEYS`]'
    /// manifests declare an `allow-…` permission for - see
    /// [`plugin_commands_for`].
    plugin_commands: Vec<String>,
}

impl CommandAcl {
    /// Loads the artifacts this build's `build.rs` wrote next to the crate.
    fn load() -> Self {
        let acl: BTreeMap<String, Manifest> = read_json("acl-manifests.json");
        let capabilities: BTreeMap<String, Capability> = read_json("capabilities.json");
        let plugin_commands: Vec<String> = WIDGET_PLUGIN_KEYS
            .iter()
            .flat_map(|key| plugin_commands_for(&acl, key))
            .collect();
        let resolved = Resolved::resolve(&acl, capabilities, Target::current())
            .expect("capabilities must resolve against the generated ACL manifests");
        let has_app_acl = resolved.has_app_acl;
        Self {
            authority: runtime_authority(acl, resolved),
            has_app_acl,
            plugin_commands,
        }
    }

    /// Whether a window may invoke `command` - the same question
    /// `Webview::on_message` asks. Widget and main windows both host a single
    /// webview that shares the window label.
    fn allows(&self, window_label: &str, command: &str) -> bool {
        self.authority
            .resolve_access(command, window_label, window_label, &Origin::Local)
            .is_some()
    }

    /// Every declared command this window label may invoke, sorted.
    fn allowed_commands(&self, window_label: &str) -> Vec<&'static str> {
        let mut allowed: Vec<&'static str> = APP_COMMANDS
            .iter()
            .copied()
            .filter(|command| self.allows(window_label, command))
            .collect();
        allowed.sort_unstable();
        allowed
    }

    /// Every [`WIDGET_PLUGIN_KEYS`] command this window label may invoke,
    /// sorted.
    fn allowed_plugin_commands(&self, window_label: &str) -> Vec<&str> {
        let mut allowed: Vec<&str> = self
            .plugin_commands
            .iter()
            .map(String::as_str)
            .filter(|command| self.allows(window_label, command))
            .collect();
        allowed.sort_unstable();
        allowed
    }
}

/// Every command `plugin_key`'s manifest declares an `allow-…` permission
/// for, as the full `plugin:<name>|<command>` identifier `resolve_access`
/// expects (see `tauri_utils::acl::resolved::Resolved::resolve`, which
/// strips the `core:` prefix and joins on `|`). Read from the generated
/// manifest rather than hand-listed, so a tauri upgrade that adds a new
/// `core:window`/`core:event` command is covered without editing this file.
fn plugin_commands_for(acl: &BTreeMap<String, Manifest>, plugin_key: &str) -> Vec<String> {
    let manifest = acl
        .get(plugin_key)
        .unwrap_or_else(|| panic!("acl-manifests.json has no '{plugin_key}' manifest"));
    let plugin_name = plugin_key.strip_prefix("core:").unwrap_or_else(|| {
        panic!("WIDGET_PLUGIN_KEYS entries must be core:-prefixed, got '{plugin_key}'")
    });
    let mut commands: Vec<String> = manifest
        .permissions
        .values()
        .flat_map(|permission| permission.commands.allow.iter())
        .map(|command| format!("plugin:{plugin_name}|{command}"))
        .collect();
    commands.sort_unstable();
    commands.dedup();
    commands
}

/// `RuntimeAuthority::new` takes the manifests only when Tauri can report
/// *why* access was denied, which is `debug_assertions` here (we never enable
/// its `dynamic-acl` feature - see `Cargo.toml`).
#[cfg_attr(not(debug_assertions), allow(unused_variables))]
fn runtime_authority(acl: BTreeMap<String, Manifest>, resolved: Resolved) -> RuntimeAuthority {
    #[cfg(debug_assertions)]
    {
        RuntimeAuthority::new(acl, resolved)
    }
    #[cfg(not(debug_assertions))]
    {
        RuntimeAuthority::new(resolved)
    }
}

fn read_json<T: serde::de::DeserializeOwned>(file_name: &str) -> T {
    let path = generated_dir().join(file_name);
    let contents = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{} not found ({error}) - build the crate first",
            path.display()
        )
    });
    serde_json::from_str(&contents).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn generated_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("gen/schemas")
}

/// The generated ACL alone cannot catch a `build.rs` revert on a developer
/// machine: `tauri-build` also globs any leftover
/// `permissions/autogenerated/*.toml` (gitignored build output) into the app
/// manifest, so a stale tree keeps resolving fine. A clean checkout fails the
/// *build* instead - "Permission allow-ipc-connection-status not found" - so
/// this asserts the one line that must not disappear either way.
#[test]
fn build_rs_declares_the_app_manifest() {
    let build_rs = include_str!("../build.rs");
    for fragment in [".app_manifest(", ".commands(APP_COMMANDS)"] {
        assert!(
            build_rs.contains(fragment),
            "build.rs must keep `{fragment}`: without an app manifest Tauri \
             stops checking the ACL for our own commands and every local \
             window may invoke every one of them"
        );
    }
}

#[test]
fn app_command_acl_is_enforced() {
    assert!(
        CommandAcl::load().has_app_acl,
        "build.rs must declare an app manifest, otherwise Tauri lets every \
         local window invoke every command and capabilities/widgets.json is \
         decorative"
    );
}

#[test]
fn the_main_window_keeps_every_command() {
    let acl = CommandAcl::load();
    let missing: Vec<_> = APP_COMMANDS
        .iter()
        .filter(|command| !acl.allows(MAIN_LABEL, command))
        .collect();
    assert!(
        missing.is_empty(),
        "capabilities/default.json is missing allow-… entries for {missing:?} - \
         the main window would break at runtime"
    );
}

#[test]
fn widget_windows_only_get_the_widget_read_surface() {
    let acl = CommandAcl::load();
    assert_eq!(acl.allowed_commands(WIDGET_LABEL), WIDGET_COMMANDS);
}

#[test]
fn widget_windows_only_get_the_widget_plugin_surface() {
    let acl = CommandAcl::load();
    assert_eq!(
        acl.allowed_plugin_commands(WIDGET_LABEL),
        WIDGET_ALLOWED_PLUGIN_COMMANDS
    );
}

#[test]
fn widget_windows_are_refused_main_window_commands() {
    let acl = CommandAcl::load();
    for command in MAIN_ONLY_COMMANDS {
        assert!(
            acl.allows(MAIN_LABEL, command),
            "the main window must still be allowed to call {command}"
        );
        assert!(
            !acl.allows(WIDGET_LABEL, command),
            "a widget window must not be allowed to call {command}"
        );
    }
}

/// Item 12-7: `updates` Install is `Configure`-tier, so the unelevated main
/// window can trigger an agent-side install. Widget windows must have no path
/// to it at all: the `updates` pillar is only reachable through the generic
/// pillar commands (there are no dedicated `updates_*` Tauri commands - any
/// added later is covered by the prefix scan), and none of them is granted to
/// a widget window. `guard_caller` (`src/widgets/scope.rs`) refuses
/// `Configure` from widget labels again at runtime.
#[test]
fn widget_windows_cannot_reach_any_updates_command_path() {
    const PILLAR_PATHS: &[&str] = &["pillar_request", "pillar_subscribe", "pillar_unsubscribe"];
    let acl = CommandAcl::load();
    let paths: Vec<&str> = PILLAR_PATHS
        .iter()
        .copied()
        .chain(
            APP_COMMANDS
                .iter()
                .copied()
                .filter(|command| command.starts_with("update")),
        )
        .collect();
    for command in &paths {
        assert!(
            APP_COMMANDS.contains(command),
            "{command} is not a registered command"
        );
        assert!(
            acl.allows(MAIN_LABEL, command),
            "the main window must reach the updates pillar via {command}"
        );
        assert!(
            !acl.allows(WIDGET_LABEL, command),
            "a widget window must not reach the updates pillar via {command}"
        );
    }
}

/// Item 19-8: `elevated_pillar_request` is the only command in the app that
/// can put a Windows consent dialog on screen, and the elevated helper behind
/// it performs an `Egress`-classified `Configure` command with an
/// administrator token. A `widget-*` window - a small, always-on-top surface
/// the user may not even associate with the main app - must never be able to
/// raise that prompt, and the main window must keep it or the whole
/// in-the-moment consent flow is unreachable.
///
/// Two independent layers, both asserted: the resolved ACL here, and
/// `scope::require_main` inside the command body (`src/elevation/mod.rs`),
/// which refuses a widget label again at runtime even if a future capability
/// file granted it.
#[test]
fn only_the_main_window_can_raise_an_elevation_prompt() {
    const COMMAND: &str = "elevated_pillar_request";
    let acl = CommandAcl::load();
    assert!(
        APP_COMMANDS.contains(&COMMAND),
        "{COMMAND} must be a registered command, or it ships with no permission at all"
    );
    assert!(
        acl.allows(MAIN_LABEL, COMMAND),
        "the main window must be able to ask for in-the-moment elevation"
    );
    assert!(
        !acl.allows(WIDGET_LABEL, COMMAND),
        "a widget window must never be able to raise an elevation prompt"
    );
    assert!(
        !acl.allows("rogue", COMMAND),
        "an unknown window label must never be able to raise an elevation prompt"
    );
    assert!(
        !acl.allowed_commands(WIDGET_LABEL).contains(&COMMAND),
        "the widget surface must stay exactly {WIDGET_COMMANDS:?}"
    );
    // And the runtime guard, so the ACL is not the only thing standing
    // between a widget window and a UAC prompt.
    let elevation = include_str!("../src/elevation/mod.rs");
    assert!(
        elevation.contains("require_main(window.label())?"),
        "elevated_pillar_request must also refuse non-main windows at runtime"
    );
}

#[test]
fn unknown_windows_get_nothing() {
    let acl = CommandAcl::load();
    assert_eq!(acl.allowed_commands("rogue"), Vec::<&str>::new());
    assert_eq!(acl.allowed_plugin_commands("rogue"), Vec::<&str>::new());
}

#[test]
fn the_declared_command_list_matches_generate_handler() {
    let source = include_str!("../src/lib.rs");
    let start = source
        .find("generate_handler![")
        .expect("lib.rs must register commands with generate_handler!")
        + "generate_handler![".len();
    let end = start
        + source[start..]
            .find(']')
            .expect("unterminated generate_handler! list");

    let mut registered: Vec<&str> = source[start..end]
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|path| path.rsplit("::").next().expect("non-empty path"))
        .collect();
    registered.sort_unstable();

    let mut declared: Vec<&str> = APP_COMMANDS.to_vec();
    declared.sort_unstable();

    assert_eq!(
        registered, declared,
        "src/commands.rs::APP_COMMANDS must name exactly the commands \
         registered in lib.rs, or the unlisted ones ship with no permission \
         at all and are refused everywhere"
    );
}
