//! Cross-platform helper commands consumed by the Settings page for
//! OS-specific elevation and agent install/start guidance copy (item 1-5).
//! Kept out of `ipc/mod.rs` since it has nothing to do with the agent
//! connection - it's local host information only.

/// The running OS, for OS-specific guidance text on the frontend
/// (elevation prompts, agent install instructions). Never fails.
#[tauri::command]
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "unknown"
    }
}
