//! What each window label may invoke, checked against the *resolved* ACL.
//!
//! These tests do not re-implement Tauri's matching: they load the ACL
//! artifacts `build.rs` generated for this very build
//! (`gen/schemas/{acl-manifests,capabilities}.json`), resolve them exactly as
//! the runtime does and ask the real [`RuntimeAuthority`] the same question
//! `Webview::on_message` asks before dispatching an `invoke`.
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
];

const MAIN_LABEL: &str = "main";
const WIDGET_LABEL: &str = "widget-abc";

/// The app's access control list as the running app resolves it.
struct CommandAcl {
    authority: RuntimeAuthority,
    /// Tauri only checks app (non-plugin) commands when this is set; it is
    /// set by `build.rs` declaring an `AppManifest`.
    has_app_acl: bool,
}

impl CommandAcl {
    /// Loads the artifacts this build's `build.rs` wrote next to the crate.
    fn load() -> Self {
        let acl: BTreeMap<String, Manifest> = read_json("acl-manifests.json");
        let capabilities: BTreeMap<String, Capability> = read_json("capabilities.json");
        let resolved = Resolved::resolve(&acl, capabilities, Target::current())
            .expect("capabilities must resolve against the generated ACL manifests");
        let has_app_acl = resolved.has_app_acl;
        Self {
            authority: runtime_authority(acl, resolved),
            has_app_acl,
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

#[test]
fn unknown_windows_get_nothing() {
    let acl = CommandAcl::load();
    assert_eq!(acl.allowed_commands("rogue"), Vec::<&str>::new());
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
