//! OS operations shared by the app (as the signed-in user), the Windows
//! agent (as LocalSystem) and the Linux root helper, so every context ends
//! processes, deletes files, finds lock holders and lists volumes with the
//! same race-safe code.
//!
//! Every public function is synchronous and blocking; callers run it on a
//! blocking thread. Nothing here keeps global state except the volume
//! probe registry, which remembers probes stuck on dead mounts.

pub mod attribution;
pub mod delete;
pub mod env;
pub mod error;
pub mod holders;
pub mod path;
pub mod proc_stat;
pub mod process;
pub mod scan;
pub mod start_time;
pub mod volumes;

#[cfg(windows)]
mod win;

pub use error::{ErrorCode, FailureList, PathFailure};
pub use start_time::StartTime;
