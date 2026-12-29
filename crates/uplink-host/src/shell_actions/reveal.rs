//! Shows a file or directory in the system file manager.

use std::path::{Path, PathBuf};

use uplink_core::DisplayPath;

use super::{Outcome, ShellActionError};

pub struct Reveal;

impl Reveal {
    /// Accepts only absolute local paths: a drive-letter or UNC share path on Windows (the
    /// `\\?\` and `\\?\UNC\` forms are normalised first), a rooted path elsewhere. Device
    /// paths (`\\.\`, `\\?\Volume{..}`, `\\?\GLOBALROOT`), quotes and control characters are
    /// refused, so the path is safe to hand to the file manager as one argument.
    pub fn validate(path: &str) -> Result<PathBuf, ShellActionError> {
        Self::validate_for(path, cfg!(windows))
    }

    /// Whether `path` names another machine (or a device), so that even checking it exists can
    /// send the user's credentials there. For paths the user did not choose; [`Self::validate`]
    /// accepts shares.
    pub fn is_network(path: &str) -> bool {
        let path = DisplayPath::normalise(path.trim().trim_matches('"').trim());
        let mut chars = path.chars();
        let separator = |c: Option<char>| matches!(c, Some('\\' | '/'));
        separator(chars.next()) && separator(chars.next())
    }

    fn validate_for(path: &str, windows: bool) -> Result<PathBuf, ShellActionError> {
        let path = path.trim();
        if path.is_empty() || path.contains('"') || path.chars().any(char::is_control) {
            return Err(ShellActionError::NotLocal);
        }
        let path = if windows {
            DisplayPath::normalise(path)
        } else {
            std::borrow::Cow::Borrowed(path)
        };
        let local = if windows {
            Self::is_windows_local(&path)
        } else {
            path.starts_with('/') && !path.starts_with("//")
        };
        if !local {
            return Err(ShellActionError::NotLocal);
        }
        Ok(PathBuf::from(path.into_owned()))
    }

    fn is_windows_local(path: &str) -> bool {
        let bytes = path.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/');
        if drive {
            return true;
        }
        // `\\server\share[\...]`; `\\?\` and `\\.\` device forms start with a symbol.
        let Some(rest) = path.strip_prefix(r"\\") else {
            return false;
        };
        let mut parts = rest.split('\\');
        let named = |part: Option<&str>| {
            part.is_some_and(|part| part.chars().next().is_some_and(|c| c.is_alphanumeric()))
        };
        named(parts.next()) && named(parts.next())
    }

    /// Selects a file in the file manager, or opens a directory.
    pub(super) fn show(path: &Path) -> Result<Outcome, ShellActionError> {
        if path.is_dir() {
            return Self::open_directory(path).map(|()| Outcome::Done);
        }
        Self::select(path)
    }

    /// Selects `path` in the computer's file manager, from a sandbox that cannot see it.
    /// Opening the folder that holds it is not possible from there, so there is no fallback.
    pub(super) fn show_in_host(path: &Path) -> Result<(), ShellActionError> {
        Self::file_manager("ShowItems", path).map_err(ShellActionError::Launch)
    }

    /// Opens the folder `path` in the computer's file manager, from a sandbox.
    pub(super) fn open_in_host(path: &Path) -> Result<(), ShellActionError> {
        Self::file_manager("ShowFolders", path).map_err(ShellActionError::Launch)
    }

    pub(super) fn open_directory(path: &Path) -> Result<(), ShellActionError> {
        open::that_detached(path).map_err(|error| ShellActionError::Launch(error.to_string()))
    }

    #[cfg(windows)]
    fn select(path: &Path) -> Result<Outcome, ShellActionError> {
        match Self::select_with_shell(path) {
            Ok(()) => Ok(Outcome::Done),
            Err(error) => {
                tracing::warn!(%error, "the shell could not select the file, using explorer");
                Self::select_with_explorer(path).map(|()| Outcome::Done)
            }
        }
    }

    /// `SHOpenFolderAndSelectItems` copes with long paths, odd characters and an Explorer
    /// window that is already open on the folder.
    #[cfg(windows)]
    fn select_with_shell(path: &Path) -> Result<(), String> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

        let native = path.to_string_lossy().replace('/', "\\");
        let wide: Vec<u16> = native.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the buffer is NUL terminated and outlives the calls; the id list is freed
        // once and COM is released only when this call initialised it.
        unsafe {
            let initialised = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            let result = if pidl.is_null() {
                Err("the path could not be resolved".to_owned())
            } else {
                let result =
                    SHOpenFolderAndSelectItems(pidl, None, 0).map_err(|error| error.to_string());
                ILFree(Some(pidl));
                result
            };
            if initialised {
                CoUninitialize();
            }
            result
        }
    }

    #[cfg(windows)]
    fn select_with_explorer(path: &Path) -> Result<(), ShellActionError> {
        use std::os::windows::process::CommandExt;

        let native = path.to_string_lossy().replace('/', "\\");
        // Explorer reports success with exit code 1, so only a failed start is an error.
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{native}\""))
            .status()
            .map(|_| ())
            .map_err(|error| ShellActionError::Launch(error.to_string()))
    }

    #[cfg(not(windows))]
    fn select(path: &Path) -> Result<Outcome, ShellActionError> {
        if Self::file_manager("ShowItems", path).is_ok() {
            return Ok(Outcome::Done);
        }
        let parent = path.parent().ok_or(ShellActionError::Missing)?;
        Self::open_directory(parent).map(|()| Outcome::OpenedParentOnly)
    }

    /// A `ShowItems` or `ShowFolders` call of `org.freedesktop.FileManager1` on the session bus.
    #[cfg(target_os = "linux")]
    fn file_manager(method: &str, path: &Path) -> Result<(), String> {
        let uri = file_uri(path);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(async {
            let connection = zbus::Connection::session()
                .await
                .map_err(|error| error.to_string())?;
            connection
                .call_method(
                    Some("org.freedesktop.FileManager1"),
                    "/org/freedesktop/FileManager1",
                    Some("org.freedesktop.FileManager1"),
                    method,
                    &(vec![uri], ""),
                )
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn file_manager(_method: &str, _path: &Path) -> Result<(), String> {
        Err("no file manager service".to_owned())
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
    use super::super::ShellActions;
    use super::*;

    #[test]
    fn windows_accepts_drive_and_share_paths() {
        for good in [
            r"C:\Program Files\App",
            "D:/tools",
            r"c:\a.exe",
            // Collectors report the extended-length forms; they are normalised, not refused.
            r"\\?\C:\file",
            r"\\?\UNC\server\share\file",
            r"\\server\share\file",
        ] {
            assert!(Reveal::validate_for(good, true).is_ok(), "{good}");
        }
        assert_eq!(
            Reveal::validate_for(r"\\?\C:\file", true).unwrap(),
            PathBuf::from(r"C:\file")
        );
        assert_eq!(
            Reveal::validate_for(r"\\?\UNC\s\h\f", true).unwrap(),
            PathBuf::from(r"\\s\h\f")
        );
        for bad in [
            r"\\.\PhysicalDrive0",
            r"\\?\Volume{1234}\x",
            r"\\?\GLOBALROOT\Device\X",
            r"\\server",
            r"\\",
            "relative\\path",
            "/usr/bin",
            "C:file",
            "",
        ] {
            assert_eq!(
                Reveal::validate_for(bad, true),
                Err(ShellActionError::NotLocal),
                "{bad}"
            );
        }
    }

    #[test]
    fn network_paths_are_told_apart_from_local_ones() {
        for network in [
            r"\\server\share",
            r"\\?\UNC\server\share\file",
            "//server/share",
            r"\/server\share",
            r#" "\\server\share" "#,
        ] {
            assert!(Reveal::is_network(network), "{network}");
        }
        for local in [r"C:\App", r"\\?\C:\App", "D:/tools", "/opt/app", ""] {
            assert!(!Reveal::is_network(local), "{local}");
        }
    }

    #[test]
    fn unix_accepts_rooted_paths_only() {
        assert!(Reveal::validate_for("/opt/my app", false).is_ok());
        for bad in ["//host/share", "rel/path", r"C:\x", "file:///etc"] {
            assert_eq!(
                Reveal::validate_for(bad, false),
                Err(ShellActionError::NotLocal),
                "{bad}"
            );
        }
    }

    #[test]
    fn quotes_and_control_characters_are_refused() {
        for bad in ["C:\\a\"b", "C:\\a\nb", "C:\\a\u{0}b", "/a\"b", "/a\tb"] {
            assert_eq!(
                Reveal::validate_for(bad, true),
                Err(ShellActionError::NotLocal),
                "{bad}"
            );
            assert_eq!(
                Reveal::validate_for(bad, false),
                Err(ShellActionError::NotLocal),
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
        assert!(!ShellActions::is_available(missing));
        assert_eq!(
            ShellActions::reveal(missing),
            Err(ShellActionError::Missing)
        );
        assert_eq!(
            ShellActions::open_folder(missing),
            Err(ShellActionError::Missing)
        );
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
