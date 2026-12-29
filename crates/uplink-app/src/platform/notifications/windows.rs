//! Windows toasts through WinRT; activation fires only while this process is alive.

use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

use tauri_winrt_notification::Toast as WinToast;
use uplink_core::build_identity::BuildIdentity;
use uplink_host::hostlog::HostLog;

use super::bridge::{Activation, Bridge};
use super::toast::Toast;

const APP_USER_MODEL_ID: &str = BuildIdentity::current().app_id;
const SHORTCUT_PREFIX: &str = BuildIdentity::current().shortcut_prefix;

/// Resolves the app id on first use and reuses it afterwards.
struct AppIdCache {
    id: OnceLock<String>,
}

impl AppIdCache {
    const fn new() -> Self {
        Self {
            id: OnceLock::new(),
        }
    }

    fn get(&self, resolve: impl FnOnce() -> String) -> &str {
        self.id.get_or_init(resolve)
    }
}

static APP_ID: AppIdCache = AppIdCache::new();

pub fn show(toast: &Toast) -> Result<(), String> {
    let target = toast.target;
    WinToast::new(APP_ID.get(app_user_model_id))
        .title(&toast.title)
        .text1(&toast.body)
        .on_activated(move |_| {
            Bridge::send(Activation {
                target,
                token: None,
            });
            Ok(())
        })
        .show()
        .map_err(|e| e.to_string())
}

/// `UPLINK_AUMID` overrides the id (dev shortcuts). Windows drops toasts for an id without a
/// Start Menu shortcut, so a missing shortcut falls back to the PowerShell id: the toast still
/// shows, but its activation may not reach this process.
fn app_user_model_id() -> String {
    if let Ok(id) = std::env::var("UPLINK_AUMID") {
        return id;
    }
    if shortcut_exists() {
        return APP_USER_MODEL_ID.to_owned();
    }
    static WARN: Once = Once::new();
    WARN.call_once(|| {
        HostLog::record(format_args!(
            "notifications: no Start Menu shortcut with an app id found; toasts use a fallback id and clicks may not activate the app"
        ));
    });
    WinToast::POWERSHELL_APP_ID.to_owned()
}

fn shortcut_exists() -> bool {
    start_menu_dirs()
        .iter()
        .any(|dir| contains_shortcut(dir, 1))
}

fn start_menu_dirs() -> Vec<PathBuf> {
    ["APPDATA", "ProgramData"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|base| {
            PathBuf::from(base)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
        .collect()
}

fn contains_shortcut(dir: &Path, depth: u8) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return depth > 0 && contains_shortcut(&path, depth - 1);
        }
        let is_link = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        is_link
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.starts_with(SHORTCUT_PREFIX))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn app_id_resolves_once_across_toasts() {
        let cache = AppIdCache::new();
        let calls = AtomicUsize::new(0);
        for _ in 0..5 {
            let id = cache.get(|| {
                calls.fetch_add(1, Ordering::SeqCst);
                "test.id".to_owned()
            });
            assert_eq!(id, "test.id");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
