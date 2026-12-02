//! Shows a file or directory in the system file manager.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Why a path could not be shown.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RevealError {
    #[error("the path is not an absolute local path")]
    NotLocal,
    #[error("the path does not exist")]
    Missing,
    #[error("the file manager could not be started: {0}")]
    Launch(String),
}

pub struct Reveal;

impl Reveal {
    /// Accepts only absolute local paths: a drive-letter path on Windows, a rooted path
    /// elsewhere. UNC, `\\?\` and `\\.\` forms, quotes and control characters are refused, so
    /// the path is safe to hand to the file manager as one argument.
    pub fn validate(path: &str) -> Result<PathBuf, RevealError> {
        Self::validate_for(path, cfg!(windows))
    }

    fn validate_for(path: &str, windows: bool) -> Result<PathBuf, RevealError> {
        let path = path.trim();
        if path.is_empty() || path.contains('"') || path.chars().any(char::is_control) {
            return Err(RevealError::NotLocal);
        }
        let local = if windows {
            let bytes = path.as_bytes();
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
        } else {
            path.starts_with('/') && !path.starts_with("//")
        };
        if !local {
            return Err(RevealError::NotLocal);
        }
        Ok(PathBuf::from(path))
    }

    /// Whether `path` is a valid local path that exists right now.
    pub fn is_available(path: &str) -> bool {
        Self::validate(path).is_ok_and(|path| path.exists())
    }

    /// Opens a directory, or opens the parent directory with a file selected. Blocking.
    pub fn show_in_folder(path: &str) -> Result<(), RevealError> {
        let path = Self::validate(path)?;
        if !path.exists() {
            return Err(RevealError::Missing);
        }
        Self::launch(&path)
    }

    /// [`Self::show_in_folder`] on a blocking task.
    pub async fn show_in_folder_async(path: String) -> Result<(), RevealError> {
        tokio::task::spawn_blocking(move || Self::show_in_folder(&path))
            .await
            .unwrap_or_else(|error| Err(RevealError::Launch(error.to_string())))
    }

    /// [`Self::is_available`] on a blocking task.
    pub async fn is_available_async(path: String) -> bool {
        tokio::task::spawn_blocking(move || Self::is_available(&path))
            .await
            .unwrap_or(false)
    }

    #[cfg(windows)]
    fn launch(path: &Path) -> Result<(), RevealError> {
        use std::os::windows::process::CommandExt;

        let native = path.to_string_lossy().replace('/', "\\");
        let mut command = Command::new("explorer.exe");
        if path.is_dir() {
            command.raw_arg(format!("\"{native}\""));
        } else {
            command.raw_arg(format!("/select,\"{native}\""));
        }
        // Explorer reports success with exit code 1, so only a failed start is an error.
        command
            .status()
            .map(|_| ())
            .map_err(|error| RevealError::Launch(error.to_string()))
    }

    #[cfg(not(windows))]
    fn launch(path: &Path) -> Result<(), RevealError> {
        if path.is_dir() {
            return Self::open_directory(path);
        }
        let shown = Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--dest=org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1.ShowItems",
            ])
            .arg(format!("array:string:{}", file_uri(path)))
            .arg("string:")
            .output()
            .is_ok_and(|output| output.status.success());
        if shown {
            return Ok(());
        }
        match path.parent() {
            Some(parent) => Self::open_directory(parent),
            None => Err(RevealError::Missing),
        }
    }

    #[cfg(not(windows))]
    fn open_directory(path: &Path) -> Result<(), RevealError> {
        open::that_detached(path).map_err(|error| RevealError::Launch(error.to_string()))
    }
}

/// `file://` URI with every byte outside the unreserved set and `/` percent-encoded.
#[cfg(not(windows))]
fn file_uri(path: &Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;

    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_accepts_drive_paths_only() {
        for good in [r"C:\Program Files\App", "D:/tools", r"c:\a.exe"] {
            assert!(Reveal::validate_for(good, true).is_ok(), "{good}");
        }
        for bad in [
            r"\\server\share\file",
            r"\\?\C:\file",
            r"\\.\PhysicalDrive0",
            "relative\\path",
            "/usr/bin",
            "C:file",
            "",
        ] {
            assert_eq!(
                Reveal::validate_for(bad, true),
                Err(RevealError::NotLocal),
                "{bad}"
            );
        }
    }

    #[test]
    fn unix_accepts_rooted_paths_only() {
        assert!(Reveal::validate_for("/opt/my app", false).is_ok());
        for bad in ["//host/share", "rel/path", r"C:\x", "file:///etc"] {
            assert_eq!(
                Reveal::validate_for(bad, false),
                Err(RevealError::NotLocal),
                "{bad}"
            );
        }
    }

    #[test]
    fn quotes_and_control_characters_are_refused() {
        for bad in ["C:\\a\"b", "C:\\a\nb", "C:\\a\u{0}b", "/a\"b", "/a\tb"] {
            assert_eq!(
                Reveal::validate_for(bad, true),
                Err(RevealError::NotLocal),
                "{bad}"
            );
            assert_eq!(
                Reveal::validate_for(bad, false),
                Err(RevealError::NotLocal),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_missing_path_is_not_available() {
        let missing = if cfg!(windows) {
            r"C:\definitely\not\here\x.exe"
        } else {
            "/definitely/not/here/x"
        };
        assert!(!Reveal::is_available(missing));
        assert_eq!(Reveal::show_in_folder(missing), Err(RevealError::Missing));
    }

    #[cfg(not(windows))]
    #[test]
    fn file_uris_encode_spaces_and_non_ascii() {
        assert_eq!(
            file_uri(Path::new("/opt/My App/\u{e9}.txt")),
            "file:///opt/My%20App/%C3%A9.txt"
        );
    }
}
