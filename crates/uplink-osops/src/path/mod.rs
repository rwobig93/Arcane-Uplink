//! Local path parsing and opening a target without following any link.

use uplink_core::entity_policy::{NormalPath, OsFlavor, PathRefusal};

use crate::error::ErrorCode;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::SafeRoot;
#[cfg(windows)]
pub use windows::SafeRoot;

/// An absolute local path for this OS, normalised by the entity policy's
/// strict rules. App-side callers apply `DisplayPath::normalise` to verbatim
/// (`\\?\`) paths before parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPath {
    normal: NormalPath,
    display: String,
}

impl LocalPath {
    pub fn parse(path: &str) -> Result<Self, PathError> {
        Self::parse_for(path, OsFlavor::current())
    }

    pub(crate) fn parse_for(path: &str, os: OsFlavor) -> Result<Self, PathError> {
        let normal = NormalPath::parse(path, os).map_err(PathError::Invalid)?;
        let display = normal.display();
        Ok(Self { normal, display })
    }

    pub fn as_str(&self) -> &str {
        &self.display
    }

    pub fn normal(&self) -> &NormalPath {
        &self.normal
    }

    pub fn segments(&self) -> &[String] {
        self.normal.segments()
    }

    pub fn join(&self, name: &str) -> Self {
        let normal = self.normal.join(name);
        let display = normal.display();
        Self { normal, display }
    }
}

impl std::fmt::Display for LocalPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.display)
    }
}

/// What the opened target is. Links are never followed, so a final
/// component that is a link is a [`EntryKind::Link`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("{0}")]
    Invalid(PathRefusal),
    #[error("the path is a drive or file system root")]
    Root,
    #[error("the path is on a network drive")]
    Network,
    #[error("the path does not exist")]
    NotFound,
    #[error("the path goes through a link at {at}")]
    LinkInPath { at: String },
    #[error("a parent of the path is not a folder: {at}")]
    NotADirectory { at: String },
    #[error("the path resolved to {actual}")]
    TargetChanged { actual: String },
    #[error("access denied")]
    AccessDenied,
    #[error("OS error {code} while opening the path")]
    Os { code: i64 },
}

impl PathError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Invalid(_) | Self::Root | Self::Network | Self::LinkInPath { .. } => {
                ErrorCode::Unsupported
            }
            Self::NotFound | Self::NotADirectory { .. } => ErrorCode::NotFound,
            Self::TargetChanged { .. } => ErrorCode::TargetChanged,
            Self::AccessDenied => ErrorCode::AccessDenied,
            Self::Os { .. } => ErrorCode::Internal,
        }
    }

    /// User-facing wording.
    pub fn message(&self) -> String {
        match self {
            Self::Invalid(refusal) => refusal.message().to_string(),
            Self::Root => "The root of a drive cannot be deleted.".to_string(),
            Self::Network => "Files on network drives cannot be changed from here. Use File Explorer or the file manager instead.".to_string(),
            Self::NotFound | Self::NotADirectory { .. } => "The item no longer exists. Refresh and try again.".to_string(),
            Self::LinkInPath { at } => format!(
                "The path goes through a link or junction at {at}. Open the folder it points to and try again."
            ),
            Self::TargetChanged { .. } => {
                "The item changed while it was being checked. Refresh and try again.".to_string()
            }
            Self::AccessDenied => "Access to this item was denied. Try again with administrator rights.".to_string(),
            Self::Os { .. } => "The item could not be opened. Check the log for details.".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_follows_the_policy_normaliser() {
        let windows = LocalPath::parse_for("c:/Users//a/./b", OsFlavor::Windows).unwrap();
        assert_eq!(windows.as_str(), "C:\\Users\\a\\b");
        assert_eq!(windows.join("c").as_str(), "C:\\Users\\a\\b\\c");
        assert!(matches!(
            LocalPath::parse_for("\\\\server\\share", OsFlavor::Windows),
            Err(PathError::Invalid(PathRefusal::NetworkOrDevice))
        ));
        let linux = LocalPath::parse_for("/tmp//x/", OsFlavor::Linux).unwrap();
        assert_eq!(linux.as_str(), "/tmp/x");
        assert!(LocalPath::parse_for("/a/../b", OsFlavor::Linux).is_err());
    }

    #[test]
    fn errors_map_to_codes_and_sentences() {
        let errors = [
            PathError::Root,
            PathError::Network,
            PathError::NotFound,
            PathError::LinkInPath { at: "C:\\x".into() },
            PathError::TargetChanged {
                actual: "C:\\y".into(),
            },
            PathError::AccessDenied,
            PathError::Os { code: 1 },
        ];
        for error in errors {
            let message = error.message();
            assert!(message.ends_with('.'), "{message}");
        }
        assert_eq!(
            PathError::LinkInPath { at: String::new() }.code(),
            ErrorCode::Unsupported
        );
    }
}
