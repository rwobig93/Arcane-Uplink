//! System-file watcher, shared by both OSes.
//!
//! Files are watched through their parent directory so an atomic replace
//! (write a temp file, rename it over the original) is still seen. Events are
//! filtered against the curated and user lists, then debounced per path.

mod debounce;

use std::sync::Arc;

use crate::host_changes::common::FileChangeSource;

#[cfg(any(windows, target_os = "linux"))]
mod source;

#[cfg(any(windows, target_os = "linux"))]
pub use source::SystemFileWatcher;

/// The watcher, when this build has one; the collector runs it for its
/// lifetime.
pub fn source() -> Option<Arc<dyn FileChangeSource>> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        Some(Arc::new(SystemFileWatcher::native()))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}
