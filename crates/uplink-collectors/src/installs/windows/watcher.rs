//! [`RegistryWatcher`]: one live `RegNotifyChangeKeyValue` subscription on a
//! single Uninstall root.
//!
//! `RegNotifyChangeKeyValue` is one-shot per call - the caveat called out in
//! the plan for this item - so the background thread re-arms it immediately
//! after every notification, before waking the caller, and keeps re-arming
//! until the watcher is dropped.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Registry::{
    RegNotifyChangeKeyValue, KEY_NOTIFY, REG_NOTIFY_CHANGE_ATTRIBUTES, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};

use crate::error::SourceError;

use super::registry::{hive_and_path, RegistryRoot};

/// Bits watched: subkeys added/removed (install/uninstall) and any value in
/// the subtree changing (e.g. `DisplayVersion` on upgrade).
const NOTIFY_FILTER: windows::Win32::System::Registry::REG_NOTIFY_FILTER =
    windows::Win32::System::Registry::REG_NOTIFY_FILTER(
        REG_NOTIFY_CHANGE_NAME.0 | REG_NOTIFY_CHANGE_LAST_SET.0 | REG_NOTIFY_CHANGE_ATTRIBUTES.0,
    );

/// `HANDLE` wraps a raw pointer, so it isn't `Send` by default even though a
/// Win32 kernel handle is safe to use from any thread; this newtype asserts
/// that for the handles we create and pass to a background thread ourselves.
#[derive(Clone, Copy)]
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

impl SendHandle {
    /// Unwraps to the plain `HANDLE`. A method (not direct `.0` field
    /// access) so a `move` closure capturing `send_handle.get()` captures
    /// the whole `Send`-asserted `SendHandle`, not just its `HANDLE` field -
    /// Rust 2021's disjoint closure captures would otherwise capture the
    /// bare (non-`Send`) field and silently defeat this wrapper.
    fn get(self) -> HANDLE {
        self.0
    }
}

/// Owns the background thread watching one registry root. Dropping it signals
/// the thread to stop and joins it.
pub struct RegistryWatcher {
    stop_event: SendHandle,
    stopped: Arc<AtomicBool>,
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

        // SAFETY: `CreateEventW` with no name/attributes just allocates a new
        // kernel event object; the returned handle is owned by us.
        let change_event =
            unsafe { CreateEventW(None, false, false, windows::core::PCWSTR::null()) }
                .map_err(|err| SourceError::Unavailable(err.to_string()))?;
        let stop_event = unsafe { CreateEventW(None, false, false, windows::core::PCWSTR::null()) }
            .map_err(|err| SourceError::Unavailable(err.to_string()))?;

        // First arm before spawning, so a change during thread startup is
        // never missed.
        arm_notification(&key, change_event)?;

        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = stopped.clone();
        let change_event = SendHandle(change_event);
        let thread_stop_event = SendHandle(stop_event);
        let thread = std::thread::Builder::new()
            .name(format!("installs-registry-watch-{}", root.label()))
            .spawn(move || {
                let _key = key; // keep the handle (and its KEY_NOTIFY access) alive
                let change_event = change_event.get();
                let stop_event = thread_stop_event.get();
                loop {
                    let handles = [change_event, stop_event];
                    // SAFETY: both handles are valid kernel objects owned by
                    // this function for the duration of the wait.
                    let result = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    match result.0 {
                        0 => {
                            // Re-arm immediately (see module doc): the
                            // notification already fired once and won't fire
                            // again until we call this again.
                            if arm_notification(&_key, change_event).is_err() {
                                break;
                            }
                            signal.notify_one();
                        }
                        _ => break, // stop event, or a wait failure - either way, stop
                    }
                }
                thread_stopped.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = CloseHandle(change_event);
                    let _ = CloseHandle(stop_event);
                }
            })
            .map_err(|err| SourceError::Io(err.to_string()))?;

        Ok(Self {
            stop_event: SendHandle(stop_event),
            stopped,
            thread: Some(thread),
        })
    }
}

fn arm_notification(key: &windows_registry::Key, event: HANDLE) -> Result<(), SourceError> {
    let hkey = windows::Win32::System::Registry::HKEY(key.as_raw());
    // SAFETY: `hkey` stays valid for the call (owned by `key`, which the
    // caller keeps alive); `event` is a valid event object owned by us.
    let status = unsafe { RegNotifyChangeKeyValue(hkey, true, NOTIFY_FILTER, Some(event), true) };
    if status.is_err() {
        return Err(SourceError::Unavailable(format!(
            "RegNotifyChangeKeyValue failed: {status:?}"
        )));
    }
    Ok(())
}

impl Drop for RegistryWatcher {
    fn drop(&mut self) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        // SAFETY: `stop_event` is a valid handle owned by this watcher until
        // the background thread closes it after observing the signal.
        unsafe {
            let _ = SetEvent(self.stop_event.get());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
