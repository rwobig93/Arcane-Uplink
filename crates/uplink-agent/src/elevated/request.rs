//! The helper's arguments and request file: every check runs inside the
//! elevated process, and the path is vetted before any filesystem call.

use std::path::{Path, PathBuf};

use serde::de::IgnoredAny;
use sha2::{Digest, Sha256};
use uplink_proto::elevated::{
    is_digest, is_request_file_name, ActionBody, ElevatedEnvelope, ElevatedKind, HelperExit,
    DIGEST_FLAG, MAX_REQUEST_AGE_MS, MAX_REQUEST_BYTES, MAX_REQUEST_SKEW_MS, REQUEST_FLAG,
    REQUEST_VERSION,
};

/// Why a request was refused before anything was submitted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("the arguments are not exactly --request <path> --digest <sha256>")]
    BadArguments,
    #[error("the request path is not a request file in a local folder")]
    BadPath,
    #[error("the digest is not 64 lowercase hexadecimal characters")]
    BadDigest,
    #[error("the request file could not be read")]
    Unreadable,
    #[error("the request is a link, a folder or not a plain file")]
    NotAFile,
    #[error("the request file is larger than 64 KiB")]
    TooLarge,
    #[error("the request file does not match the approved digest")]
    DigestMismatch,
    #[error("the request is malformed")]
    Malformed,
    #[error("the request version is not supported")]
    UnsupportedVersion,
    #[error("the request is not for this helper")]
    WrongKind,
    #[error("the request is stamped in the future")]
    FromTheFuture,
    #[error("the request expired before it was approved")]
    Expired,
}

impl RequestError {
    pub fn exit(&self) -> HelperExit {
        match self {
            RequestError::Expired => HelperExit::Expired,
            _ => HelperExit::Refused,
        }
    }

    /// Stable lowercase name for the audit line.
    pub fn label(&self) -> &'static str {
        match self {
            RequestError::BadArguments => "bad_arguments",
            RequestError::BadPath => "bad_path",
            RequestError::BadDigest => "bad_digest",
            RequestError::Unreadable => "unreadable",
            RequestError::NotAFile => "not_a_file",
            RequestError::TooLarge => "too_large",
            RequestError::DigestMismatch => "digest_mismatch",
            RequestError::Malformed => "malformed",
            RequestError::UnsupportedVersion => "unsupported_version",
            RequestError::WrongKind => "wrong_kind",
            RequestError::FromTheFuture => "from_the_future",
            RequestError::Expired => "expired",
        }
    }
}

/// `--request <path> --digest <hex>`, both exactly once, nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperArgs {
    pub request: PathBuf,
    pub digest: String,
}

impl HelperArgs {
    /// Parses and shape-checks the arguments after the subcommand. Touches
    /// no file.
    pub fn parse(args: &[String]) -> Result<Self, RequestError> {
        let mut request = None;
        let mut digest = None;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let slot = match flag.as_str() {
                REQUEST_FLAG => &mut request,
                DIGEST_FLAG => &mut digest,
                _ => return Err(RequestError::BadArguments),
            };
            if slot.is_some() {
                return Err(RequestError::BadArguments);
            }
            *slot = Some(args.next().ok_or(RequestError::BadArguments)?.clone());
        }
        let (Some(request), Some(digest)) = (request, digest) else {
            return Err(RequestError::BadArguments);
        };
        if !is_digest(&digest) {
            return Err(RequestError::BadDigest);
        }
        RequestPath::validate(&request)?;
        Ok(Self {
            request: PathBuf::from(request),
            digest,
        })
    }
}

/// The shape a request path must have.
pub struct RequestPath;

impl RequestPath {
    /// An absolute drive-letter path (`C:\...`) with backslashes only, no
    /// `\\?\`, UNC, device or stream form, no `.` or `..` or empty component,
    /// no control character, and a leaf shaped like the app's request files.
    pub fn validate(path: &str) -> Result<(), RequestError> {
        let bytes = path.as_bytes();
        let drive_letter = bytes.len() > 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\';
        if !drive_letter
            || path.contains('/')
            || path[2..].contains(':')
            || path.chars().any(char::is_control)
        {
            return Err(RequestError::BadPath);
        }
        let components: Vec<&str> = path[3..].split('\\').collect();
        if components
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
        {
            return Err(RequestError::BadPath);
        }
        match components.last() {
            Some(leaf) if is_request_file_name(leaf) => Ok(()),
            _ => Err(RequestError::BadPath),
        }
    }
}

/// Reads a request file once, refusing links, folders and oversize files.
pub trait RequestReader {
    fn read(&self, path: &Path) -> Result<Vec<u8>, RequestError>;
}

/// The real filesystem. On Windows the file is opened with
/// `FILE_FLAG_OPEN_REPARSE_POINT`, so a link is opened as itself and refused
/// rather than followed. Opened read-only; never written, renamed or deleted.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileRequestReader;

impl RequestReader for FileRequestReader {
    fn read(&self, path: &Path) -> Result<Vec<u8>, RequestError> {
        use std::io::Read;

        let file = open_no_follow(path).map_err(|_| RequestError::Unreadable)?;
        let metadata = file.metadata().map_err(|_| RequestError::Unreadable)?;
        if !metadata.is_file() || is_reparse_point(&metadata) {
            return Err(RequestError::NotAFile);
        }
        if metadata.len() > MAX_REQUEST_BYTES {
            return Err(RequestError::TooLarge);
        }
        let mut bytes = Vec::new();
        file.take(MAX_REQUEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| RequestError::Unreadable)?;
        if bytes.len() as u64 > MAX_REQUEST_BYTES {
            return Err(RequestError::TooLarge);
        }
        Ok(bytes)
    }
}

#[cfg(windows)]
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(windows))]
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::other("a link"));
    }
    std::fs::File::open(path)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// Lowercase hex sha256 of `bytes`.
pub fn digest_of(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes)
        .as_slice()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Reads the request at `args.request`, checks it against the approved
/// digest, the version, the kind and the freshness window, and decodes the
/// action body with the agent's own types.
pub fn load_action(
    args: &HelperArgs,
    reader: &dyn RequestReader,
    now_ms: i64,
) -> Result<ElevatedEnvelope<ActionBody>, RequestError> {
    load_request(args, reader, now_ms, ElevatedKind::Action)
}

/// [`load_action`] for any request kind and body.
pub fn load_request<B: serde::de::DeserializeOwned>(
    args: &HelperArgs,
    reader: &dyn RequestReader,
    now_ms: i64,
    kind: ElevatedKind,
) -> Result<ElevatedEnvelope<B>, RequestError> {
    let bytes = reader.read(&args.request)?;
    if digest_of(&bytes) != args.digest {
        return Err(RequestError::DigestMismatch);
    }
    let head: ElevatedEnvelope<IgnoredAny> =
        serde_json::from_slice(&bytes).map_err(|_| RequestError::Malformed)?;
    if head.version != REQUEST_VERSION {
        return Err(RequestError::UnsupportedVersion);
    }
    if head.kind != kind {
        return Err(RequestError::WrongKind);
    }
    if head.created_at_ms.saturating_sub(now_ms) > MAX_REQUEST_SKEW_MS {
        return Err(RequestError::FromTheFuture);
    }
    if now_ms.saturating_sub(head.created_at_ms) > MAX_REQUEST_AGE_MS {
        return Err(RequestError::Expired);
    }
    serde_json::from_slice(&bytes).map_err(|_| RequestError::Malformed)
}
