//! Locations of host-owned files.

use std::path::PathBuf;

/// Identifier of the desktop application; names the per-user config directory.
pub const APP_IDENTIFIER: &str = "dev.arcaneuplink.app";

/// Per-user application config directory (`<config dir>/dev.arcaneuplink.app`).
pub fn app_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(APP_IDENTIFIER))
}

/// Per-user application cache directory (`<cache dir>/dev.arcaneuplink.app`:
/// `%LOCALAPPDATA%` on Windows, `$XDG_CACHE_HOME` or `~/.cache` on Linux).
pub fn app_cache_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join(APP_IDENTIFIER))
}
