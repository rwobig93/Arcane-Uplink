// The app's IPC command surface, as names.
//
// Single source of truth, consumed twice:
//
// 1. `build.rs` `include!`s this file and hands the list to
//    `tauri_build::AppManifest::commands`, which autogenerates an
//    `allow-<kebab-case-name>` / `deny-<kebab-case-name>` permission per
//    command. Declaring an app manifest at all is what makes Tauri check
//    the ACL for our own commands (not just plugin ones) - without it every
//    local window, widget windows included, may invoke every command.
// 2. `tests/command_acl.rs` resolves the real ACL from the generated
//    artifacts and asserts what each window label may call, and that this
//    list still matches `generate_handler!` in `lib.rs`.
//
// **Adding a command:** add it to `generate_handler!` in `lib.rs`, add its
// name here, then grant `allow-<name>` in `capabilities/default.json` (the
// main window) - a command nobody is granted is refused everywhere, which
// is the intended fail-closed default. Only add it to
// `capabilities/widgets.json` if a widget window genuinely needs it; the
// permission name is the command name with `_` replaced by `-`, e.g.
// `current_location` -> `allow-current-location`.
//
// Keep this file free of anything `build.rs` does not use: it is compiled
// into the build script as well, where an unused item is a `dead_code`
// warning (and warnings are denied in CI).

/// Every command registered with `tauri::generate_handler!` in `lib.rs`.
pub const APP_COMMANDS: &[&str] = &[
    "ipc_connection_status",
    "agent_status",
    "agent_set_log_level",
    "pillar_request",
    "pillar_subscribe",
    "pillar_unsubscribe",
    "pillar_mode",
    "tray_status",
    "set_close_to_tray_enabled",
    "current_platform",
    "current_location",
    "elevated_pillar_request",
    "widgets_list",
    "widget_get",
    "widgets_feed_latest",
    "widgets_add",
    "widgets_remove",
    "widgets_set_open",
    "widgets_set_mode",
    "widgets_set_settings",
    "widgets_set_keep_open",
    "ui_storage_health",
    "ui_storage_request_reset",
];
