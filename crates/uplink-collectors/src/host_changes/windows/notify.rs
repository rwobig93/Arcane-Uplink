//! Device interface arrival/removal notifications through
//! `CM_Register_Notification`, which, unlike `WM_DEVICECHANGE`, works from a
//! service running as LocalSystem.

use std::ffi::c_void;
use std::mem::size_of;

use parking_lot::Mutex;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Register_Notification, CM_Unregister_Notification, CM_NOTIFY_ACTION,
    CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL,
    CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_FLAG_ALL_INTERFACE_CLASSES,
    CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS, HCMNOTIFICATION,
};

use crate::host_changes::common::ScanWake;

/// A live notification registration; unregisters on drop.
pub struct Registration {
    handle: HCMNOTIFICATION,
    // Owned so the pointer handed to the callback stays valid until after
    // the unregistration in `drop`.
    _wake: Box<ScanWake>,
}

// The handle is an opaque token and `ScanWake` is `Send + Sync`.
unsafe impl Send for Registration {}
unsafe impl Sync for Registration {}

impl Registration {
    /// Registers for arrival and removal of every device interface class.
    pub fn register(wake: ScanWake) -> Result<Self, String> {
        let wake = Box::new(wake);
        let filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            Flags: CM_NOTIFY_FILTER_FLAG_ALL_INTERFACE_CLASSES,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        let mut handle = HCMNOTIFICATION::default();
        let status = unsafe {
            CM_Register_Notification(
                &filter,
                Some(&*wake as *const ScanWake as *const c_void),
                Some(on_event),
                &mut handle,
            )
        };
        if status == CR_SUCCESS {
            Ok(Self {
                handle,
                _wake: wake,
            })
        } else {
            Err(format!("CM_Register_Notification returned {:#x}", status.0))
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = unsafe { CM_Unregister_Notification(self.handle) };
    }
}

/// Runs on a system thread pool thread: only signals a rescan.
unsafe extern "system" fn on_event(
    _handle: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL
        || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
    {
        // SAFETY: `context` is the `ScanWake` boxed in the `Registration`,
        // which outlives the registration.
        unsafe { &*(context as *const ScanWake) }.notify();
    }
    0
}

/// How the sources learn about changes between polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyMode {
    NotStarted,
    /// Notifications request an immediate rescan.
    Notified,
    /// Registration failed; only the collector's periodic scan finds changes.
    PollingOnly,
}

/// Starts the registration once for all sources sharing it.
pub struct DeviceNotifier {
    state: Mutex<NotifierState>,
}

struct NotifierState {
    mode: NotifyMode,
    registration: Option<Registration>,
}

impl DeviceNotifier {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(NotifierState {
                mode: NotifyMode::NotStarted,
                registration: None,
            }),
        }
    }

    #[cfg(test)]
    pub fn mode(&self) -> NotifyMode {
        self.state.lock().mode
    }

    /// Registers with `register` on the first call; later calls are no-ops.
    /// A failed registration is logged and leaves polling as the only
    /// trigger.
    pub fn start(
        &self,
        wake: ScanWake,
        register: impl FnOnce(ScanWake) -> Result<Option<Registration>, String>,
    ) {
        let mut state = self.state.lock();
        if state.mode != NotifyMode::NotStarted {
            return;
        }
        match register(wake) {
            Ok(registration) => {
                state.registration = registration;
                state.mode = NotifyMode::Notified;
            }
            Err(err) => {
                tracing::warn!(%err, "device notifications unavailable, polling only");
                state.mode = NotifyMode::PollingOnly;
            }
        }
    }
}

impl Default for DeviceNotifier {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_failure_falls_back_to_polling() {
        let notifier = DeviceNotifier::new();
        notifier.start(ScanWake::default(), |_| Err("denied".to_string()));
        assert_eq!(notifier.mode(), NotifyMode::PollingOnly);
    }

    #[test]
    fn registration_happens_once() {
        let notifier = DeviceNotifier::new();
        let mut calls = 0;
        for _ in 0..2 {
            notifier.start(ScanWake::default(), |_| {
                calls += 1;
                Ok(None)
            });
        }
        assert_eq!(calls, 1);
        assert_eq!(notifier.mode(), NotifyMode::Notified);
    }

    #[test]
    #[ignore = "registers against the live PnP manager"]
    fn live_registration_succeeds() {
        assert!(Registration::register(ScanWake::default()).is_ok());
    }
}
