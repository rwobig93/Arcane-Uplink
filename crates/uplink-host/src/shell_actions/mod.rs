//! Non-privileged OS actions that menus and buttons need: show a file in the file manager,
//! open a folder, open a link in the browser and open Windows Event Viewer on one event.
//! Everything here runs in the unprivileged app and is independent of any GUI framework.
//!
//! In a Flatpak the paths shown are the computer's, which the sandbox cannot see, so they are
//! not checked for existence and only the file manager on the session bus can show them.

mod event_viewer;
mod reveal;
mod service_gui;
mod url;

pub use event_viewer::EventViewerTarget;
pub use reveal::Reveal;
pub use service_gui::{open_services_console, ServiceGui, ServiceGuis};
pub use url::{LookupLink, UrlBuilder};

use std::path::PathBuf;

use uplink_core::flatpak::Flatpak;
use uplink_core::SafeUrl;

/// Why an action could not be performed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShellActionError {
    #[error("the path is not an absolute local path")]
    NotLocal,
    #[error("the path does not exist")]
    Missing,
    #[error("{0}")]
    Launch(String),
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("the lookup address in Settings is not valid")]
    InvalidUrl,
    #[error("there is nothing to look up")]
    EmptyQuery,
}

/// What an action did when it succeeded but not exactly as asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The file could not be selected, so its folder was opened instead.
    OpenedParentOnly,
}

/// Entry point for the actions; the `*_async` forms run on a blocking task.
pub struct ShellActions;

impl ShellActions {
    /// Shows a file selected in the file manager, or opens a directory. Blocking.
    pub fn reveal(path: &str) -> Result<Outcome, ShellActionError> {
        let sandboxed = Flatpak::is_active();
        let path = Self::existing(path, sandboxed)?;
        if sandboxed {
            return Reveal::show_in_host(&path).map(|()| Outcome::Done);
        }
        Reveal::show(&path)
    }

    /// Opens a directory, or the parent directory of a file. Blocking.
    pub fn open_folder(path: &str) -> Result<Outcome, ShellActionError> {
        let sandboxed = Flatpak::is_active();
        let path = Self::existing(path, sandboxed)?;
        if sandboxed {
            return Reveal::open_in_host(&path).map(|()| Outcome::Done);
        }
        let folder = if path.is_dir() {
            path
        } else {
            path.parent()
                .map(PathBuf::from)
                .ok_or(ShellActionError::Missing)?
        };
        Reveal::open_directory(&folder).map(|()| Outcome::Done)
    }

    /// Opens a link in the default browser. Blocking.
    pub fn open_url(url: &SafeUrl) -> Result<(), ShellActionError> {
        open::that_detached(url.as_str())
            .map_err(|error| ShellActionError::Launch(error.to_string()))
    }

    /// Opens Windows Event Viewer on one event. Blocking.
    pub fn open_event(target: &EventViewerTarget) -> Result<(), ShellActionError> {
        target.open()
    }

    pub async fn reveal_async(path: String) -> Result<Outcome, ShellActionError> {
        Self::blocking(move || Self::reveal(&path)).await
    }

    pub async fn open_folder_async(path: String) -> Result<Outcome, ShellActionError> {
        Self::blocking(move || Self::open_folder(&path)).await
    }

    pub async fn open_url_async(url: SafeUrl) -> Result<(), ShellActionError> {
        Self::blocking(move || Self::open_url(&url)).await
    }

    pub async fn open_event_async(target: EventViewerTarget) -> Result<(), ShellActionError> {
        Self::blocking(move || Self::open_event(&target)).await
    }

    /// Whether `path` is a valid local path that exists right now; in a Flatpak, where that
    /// cannot be told, whether it is a valid local path.
    pub fn is_available(path: &str) -> bool {
        Self::existing(path, Flatpak::is_active()).is_ok()
    }

    pub async fn is_available_async(path: String) -> bool {
        tokio::task::spawn_blocking(move || Self::is_available(&path))
            .await
            .unwrap_or(false)
    }

    fn existing(path: &str, sandboxed: bool) -> Result<PathBuf, ShellActionError> {
        let path = Reveal::validate(path)?;
        if !sandboxed && !path.exists() {
            return Err(ShellActionError::Missing);
        }
        Ok(path)
    }

    async fn blocking<T: Send + 'static>(
        work: impl FnOnce() -> Result<T, ShellActionError> + Send + 'static,
    ) -> Result<T, ShellActionError> {
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| Err(ShellActionError::Launch(error.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_the_sandbox_cannot_see_is_not_called_missing() {
        let hidden = if cfg!(windows) {
            r"C:\definitely\not\here\x.exe"
        } else {
            "/definitely/not/here/x"
        };
        assert_eq!(
            ShellActions::existing(hidden, false),
            Err(ShellActionError::Missing)
        );
        assert_eq!(
            ShellActions::existing(hidden, true),
            Ok(PathBuf::from(hidden))
        );
        assert_eq!(
            ShellActions::existing("relative", true),
            Err(ShellActionError::NotLocal)
        );
    }
}
