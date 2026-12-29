//! [`RegistryWatcher`]: one live `RegNotifyChangeKeyValue` subscription on a
//! single Uninstall root.
//!
//! `RegNotifyChangeKeyValue` is one-shot per call, so the background thread re-arms it immediately
//! after every notification, before waking the caller, and keeps re-arming
//! until the watcher is dropped.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;

use tokio::sync::Notify;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Registry::{
    RegNotifyChangeKeyValue, KEY_NOTIFY, REG_NOTIFY_CHANGE_ATTRIBUTES, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME, REG_NOTIFY_THREAD_AGNOSTIC,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};

use crate::error::SourceError;

use super::registry::{hive_and_path, RegistryRoot};

/// Bits watched: subkeys added/removed (install/uninstall) and any value in
/// the subtree changing (e.g. `DisplayVersion` on upgrade). Without the
/// thread-agnostic bit the event also fires when the arming thread exits.
const NOTIFY_FILTER: windows::Win32::System::Registry::REG_NOTIFY_FILTER =
    windows::Win32::System::Registry::REG_NOTIFY_FILTER(
        REG_NOTIFY_CHANGE_NAME.0
            | REG_NOTIFY_CHANGE_LAST_SET.0
            | REG_NOTIFY_CHANGE_ATTRIBUTES.0
            | REG_NOTIFY_THREAD_AGNOSTIC.0,
    );

/// Owns the background thread watching one registry root. Dropping it signals
/// the thread to stop and joins it.
pub struct RegistryWatcher {
    stop_event: Arc<OwnedHandle>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RegistryWatcher {
    /// Arms a watcher on `root`, calling `signal.notify_one()` every time the
    /// key's subtree changes.
    pub fn arm(root: &RegistryRoot, signal: Arc<Notify>) -> Result<Self, SourceError> {
        let (hive, path) = hive_and_path(root);
        let key = hive
            .options()
            .read()
            .access(KEY_NOTIFY.0)
            .open(&path)
            .map_err(|err| SourceError::Unavailable(err.to_string()))?;
        Self::arm_key(key, root.label(), signal)
    }

    fn arm_key(
        key: windows_registry::Key,
        label: &str,
        signal: Arc<Notify>,
    ) -> Result<Self, SourceError> {
        let change_event = create_event()?;
        let stop_event = Arc::new(create_event()?);

        // First arm before spawning, so a change during thread startup is
        // never missed.
        arm_notification(&key, &change_event)?;

        let thread_stop_event = stop_event.clone();
        let thread = std::thread::Builder::new()
            .name(format!("installs-registry-watch-{label}"))
            .spawn(move || {
                let _key = key; // keep the handle (and its KEY_NOTIFY access) alive
                loop {
                    let handles = [raw(&change_event), raw(&thread_stop_event)];
                    // SAFETY: both handles are valid kernel objects owned by
                    // this thread for the duration of the wait.
                    let result = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    match result.0 {
                        0 => {
                            // Re-arm immediately (see module doc): the
                            // notification already fired once and won't fire
                            // again until we call this again.
                            if arm_notification(&_key, &change_event).is_err() {
                                break;
                            }
                            signal.notify_one();
                        }
                        _ => break, // stop event, or a wait failure - either way, stop
                    }
                }
            })
            .map_err(|err| SourceError::Io(err.to_string()))?;

        Ok(Self {
            stop_event,
            thread: Some(thread),
        })
    }
}

/// An unnamed auto-reset event.
fn create_event() -> Result<OwnedHandle, SourceError> {
    // SAFETY: `CreateEventW` with no name/attributes just allocates a new
    // kernel event object.
    let event = unsafe { CreateEventW(None, false, false, windows::core::PCWSTR::null()) }
        .map_err(|err| SourceError::Unavailable(err.to_string()))?;
    // SAFETY: the handle is new and nothing else closes it.
    Ok(unsafe { OwnedHandle::from_raw_handle(event.0) })
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn arm_notification(key: &windows_registry::Key, event: &OwnedHandle) -> Result<(), SourceError> {
    let hkey = windows::Win32::System::Registry::HKEY(key.as_raw());
    // SAFETY: `hkey` stays valid for the call (owned by `key`, which the
    // caller keeps alive); `event` is a valid event object owned by us.
    let status =
        unsafe { RegNotifyChangeKeyValue(hkey, true, NOTIFY_FILTER, Some(raw(event)), true) };
    if status.is_err() {
        return Err(SourceError::Unavailable(format!(
            "RegNotifyChangeKeyValue failed: {status:?}"
        )));
    }
    Ok(())
}

impl Drop for RegistryWatcher {
    fn drop(&mut self) {
        // SAFETY: `stop_event` stays open while this watcher holds it.
        unsafe {
            let _ = SetEvent(raw(&self.stop_event));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use windows::Win32::System::Registry::KEY_QUERY_VALUE;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    use super::*;

    fn handle_count() -> u32 {
        let mut count = 0;
        // SAFETY: out parameter for the count of this process.
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.unwrap();
        count
    }

    #[test]
    fn a_failed_arm_leaves_no_handles_behind() {
        // A key without the notify right cannot be armed.
        let attempts = 500;
        let before = handle_count();
        for _ in 0..attempts {
            let key = windows_registry::CURRENT_USER
                .options()
                .access(KEY_QUERY_VALUE.0)
                .open("Software")
                .unwrap();
            let armed = RegistryWatcher::arm_key(key, "test", Arc::new(Notify::new()));
            assert!(armed.is_err());
        }
        // Other tests open handles meanwhile, far fewer than a leak would.
        let grown = handle_count().saturating_sub(before);
        assert!(grown < attempts, "{grown} handles left open");
    }

    /// Inventories arm on pool threads, which exit when idle.
    /// The machine root, as a fresh account has no Uninstall key of its own.
    #[tokio::test]
    async fn the_arming_thread_ending_is_not_a_change() {
        let signal = Arc::new(Notify::new());
        let arming = signal.clone();
        let watcher =
            std::thread::spawn(move || RegistryWatcher::arm(&RegistryRoot::LocalMachine, arming))
                .join()
                .unwrap()
                .unwrap();
        let change = tokio::time::timeout(Duration::from_secs(1), signal.notified()).await;
        assert!(change.is_err(), "signalled without a change");
        drop(watcher);
    }
}
