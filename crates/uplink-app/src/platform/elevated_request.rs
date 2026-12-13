//! Request files and the launcher for the short-lived elevated helpers in
//! `uplink-agent.exe` (`elevated-action`, `elevated-scan`).
//!
//! The app writes one request per launch to a new file in the Windows temp
//! folder (`<SystemRoot>\Temp`, `SystemRoot` read from the machine registry):
//! any administrator account can read it there, which a standard user needs
//! when an administrator answers the prompt, while other standard users
//! cannot open it. The sha256 of the exact bytes goes on the helper's command
//! line, so a same-user process that swaps the file only makes the helper
//! refuse. The file is deleted when the [`ElevatedRequestFile`] drops, on
//! every path; the elevated side only reads it.

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use uplink_proto::elevated::{
    request_file_name, ElevatedEnvelope, ElevatedKind, HelperExit, RequestedBy, DIGEST_FLAG,
    MAX_REQUEST_BYTES, REQUEST_FLAG, REQUEST_VERSION,
};

use super::elevation::{ElevatedLaunch, Elevation, ElevationError};

/// File name of the agent executable installed beside the app.
#[cfg(windows)]
pub const AGENT_EXE: &str = "uplink-agent.exe";
#[cfg(not(windows))]
pub const AGENT_EXE: &str = "uplink-agent";
/// How long the app waits for the action helper after the prompt was
/// answered; the helper ends itself sooner.
pub const ACTION_WAIT_LIMIT: Duration = Duration::from_secs(60);

/// Why an elevated helper did not submit its request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ElevatedActionError {
    /// The user dismissed the prompt; no process was started.
    #[error("The administrator prompt was cancelled.")]
    Cancelled,
    #[error("This needs administrator approval, which isn't available here: {0}")]
    Unavailable(String),
    /// The request is invalid before any prompt.
    #[error("{0}")]
    Invalid(String),
    #[error("Windows didn't give the helper administrator rights. Ask an administrator.")]
    NotElevated,
    #[error("The request was refused.")]
    Refused,
    #[error("The Arcane Uplink service isn't running.")]
    ServiceUnreachable,
    #[error("The Arcane Uplink service refused the request.")]
    ServiceRefused,
    #[error("The request waited too long for approval. Try again.")]
    Expired,
    #[error("The administrator helper didn't finish in time.")]
    TimedOut,
    #[error("The administrator helper failed: {0}")]
    Failed(String),
}

impl ElevatedActionError {
    /// The meaning of a helper's exit code; `Ok` only for a submitted request.
    pub fn from_exit_code(code: Option<u32>) -> Result<(), Self> {
        let Some(code) = code else {
            return Err(Self::Failed("its exit code could not be read".into()));
        };
        match HelperExit::from_code(code) {
            Some(HelperExit::Submitted) => Ok(()),
            Some(HelperExit::NotElevated) => Err(Self::NotElevated),
            Some(HelperExit::Refused) => Err(Self::Refused),
            Some(HelperExit::ServiceUnreachable) => Err(Self::ServiceUnreachable),
            Some(HelperExit::ServiceRefused) => Err(Self::ServiceRefused),
            Some(HelperExit::Failed) => Err(Self::Failed("it stopped early".into())),
            Some(HelperExit::Unsupported) => Err(Self::Unavailable(
                "the helper doesn't support this system".into(),
            )),
            Some(HelperExit::Expired) => Err(Self::Expired),
            Some(
                HelperExit::ScanNotEligible
                | HelperExit::ScanPipeCheckFailed
                | HelperExit::ScanReadFailed,
            )
            | None => Err(Self::Failed(format!("exit code {code}"))),
        }
    }
}

impl From<ElevationError> for ElevatedActionError {
    fn from(err: ElevationError) -> Self {
        match err {
            ElevationError::Cancelled => Self::Cancelled,
            ElevationError::Failed(reason) => Self::Failed(reason),
        }
    }
}

/// One request file, deleted when dropped.
#[derive(Debug)]
pub struct ElevatedRequestFile {
    path: PathBuf,
    digest: String,
}

impl ElevatedRequestFile {
    /// Writes the envelope to a new, randomly named file in `folder`.
    /// Refuses to replace an existing file.
    pub fn create_in<B: Serialize>(
        folder: &Path,
        kind: ElevatedKind,
        requested_by: RequestedBy,
        created_at_ms: i64,
        body: B,
    ) -> Result<Self, ElevatedActionError> {
        let envelope = ElevatedEnvelope {
            version: REQUEST_VERSION,
            kind,
            created_at_ms,
            requested_by,
            body,
        };
        let bytes = serde_json::to_vec(&envelope)
            .map_err(|err| ElevatedActionError::Invalid(err.to_string()))?;
        if bytes.len() as u64 > MAX_REQUEST_BYTES {
            return Err(ElevatedActionError::Invalid(
                "The request is too large. Choose fewer items.".into(),
            ));
        }
        let path = folder.join(request_file_name());
        Self::write_new(&path, &bytes).map_err(|err| {
            ElevatedActionError::Unavailable(format!("the request could not be written ({err})"))
        })?;
        Ok(Self {
            path,
            digest: sha256_hex(&bytes),
        })
    }

    fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        if written.is_err() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
        written
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }
}

impl Drop for ElevatedRequestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Lowercase hex sha256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .as_slice()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The folder request files go in: `<SystemRoot>\Temp` from the machine
/// registry, never the `SystemRoot` or `TEMP` variables.
pub fn request_folder() -> Result<PathBuf, ElevatedActionError> {
    #[cfg(windows)]
    {
        windows_dir()
            .map(|dir| dir.join("Temp"))
            .map_err(|err| ElevatedActionError::Unavailable(err.to_string()))
    }
    #[cfg(not(windows))]
    {
        Err(ElevatedActionError::Unavailable(
            "administrator prompts exist only on Windows".into(),
        ))
    }
}

#[cfg(windows)]
pub(crate) fn windows_dir() -> io::Result<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

    let mut buffer = [0u16; 260];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: `buffer` holds `size` writable bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("SystemRoot"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return Err(io::Error::other(format!(
            "cannot find the Windows folder ({})",
            status.0
        )));
    }
    let chars = (size as usize / 2).saturating_sub(1);
    Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..chars])))
}

/// Who the app says it is, recorded by the agent and never trusted.
pub fn requested_by() -> Result<RequestedBy, ElevatedActionError> {
    #[cfg(windows)]
    {
        let sid = Elevation::current_user_sid()
            .map_err(|err| ElevatedActionError::Unavailable(err.to_string()))?;
        Ok(RequestedBy {
            sid,
            pid: std::process::id(),
        })
    }
    #[cfg(not(windows))]
    {
        Err(ElevatedActionError::Unavailable(
            "administrator prompts exist only on Windows".into(),
        ))
    }
}

/// Starts a helper elevated and waits for its exit code.
pub trait ElevatedStarter: Send + Sync {
    /// `Ok(None)` when the exit code could not be read.
    fn run(
        &self,
        launch: &ElevatedLaunch,
        wait_limit: Duration,
    ) -> Result<Option<u32>, ElevatedActionError>;
}

/// The UAC prompt through `ShellExecuteExW` `runas`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UacStarter;

impl ElevatedStarter for UacStarter {
    /// Blocks until the prompt is answered and the helper exits or the limit
    /// passes; call it from a worker thread, never the UI thread.
    fn run(
        &self,
        launch: &ElevatedLaunch,
        wait_limit: Duration,
    ) -> Result<Option<u32>, ElevatedActionError> {
        let child = Elevation::run_elevated(launch)?;
        let (done, exited) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(child.wait());
        });
        exited
            .recv_timeout(wait_limit)
            .map_err(|_| ElevatedActionError::TimedOut)
    }
}

/// The agent executable installed beside the app and how it is started.
#[derive(Debug, Clone)]
pub struct ElevatedHelperLauncher {
    agent: PathBuf,
    wait_limit: Duration,
}

impl ElevatedHelperLauncher {
    pub fn new(agent: impl Into<PathBuf>, wait_limit: Duration) -> Self {
        Self {
            agent: agent.into(),
            wait_limit,
        }
    }

    /// `uplink-agent.exe` in this executable's folder; never `PATH`.
    pub fn beside_this_app(wait_limit: Duration) -> Result<Self, ElevatedActionError> {
        let exe = std::env::current_exe()
            .map_err(|err| ElevatedActionError::Unavailable(err.to_string()))?;
        let agent = exe
            .parent()
            .map(|dir| dir.join(AGENT_EXE))
            .filter(|agent| agent.is_file())
            .ok_or_else(|| {
                ElevatedActionError::Unavailable(format!("{AGENT_EXE} is not installed"))
            })?;
        Ok(Self::new(agent, wait_limit))
    }

    /// The hidden elevated launch of `subcommand` for `request`.
    pub fn launch(&self, subcommand: &str, request: &ElevatedRequestFile) -> ElevatedLaunch {
        let args = [
            subcommand.to_owned(),
            REQUEST_FLAG.to_owned(),
            request.path().to_string_lossy().into_owned(),
            DIGEST_FLAG.to_owned(),
            request.digest().to_owned(),
        ];
        ElevatedLaunch::new(&self.agent, &args).hidden()
    }

    /// Runs the helper and maps its exit code.
    pub fn run(
        &self,
        starter: &dyn ElevatedStarter,
        subcommand: &str,
        request: &ElevatedRequestFile,
    ) -> Result<(), ElevatedActionError> {
        let code = starter.run(&self.launch(subcommand, request), self.wait_limit)?;
        ElevatedActionError::from_exit_code(code)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh folder under the system temp folder, removed on drop.
    pub struct ScratchDir(PathBuf);

    impl ScratchDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "uplink-elevated-request-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::elevated::is_request_file_name;

    use super::test_support::ScratchDir;
    use super::*;

    fn caller() -> RequestedBy {
        RequestedBy {
            sid: "S-1-5-21-1-1001".into(),
            pid: 7,
        }
    }

    #[test]
    fn the_file_holds_the_envelope_and_its_digest_and_goes_away_on_drop() {
        let dir = ScratchDir::new();
        let file = ElevatedRequestFile::create_in(
            dir.path(),
            ElevatedKind::Action,
            caller(),
            1_000,
            serde_json::json!({ "x": 1 }),
        )
        .unwrap();
        let leaf = file.path().file_name().unwrap().to_str().unwrap();
        assert!(is_request_file_name(leaf), "{leaf}");
        let bytes = std::fs::read(file.path()).unwrap();
        assert_eq!(file.digest(), sha256_hex(&bytes));
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], REQUEST_VERSION);
        assert_eq!(value["kind"], "action");
        assert_eq!(value["requested_by"]["sid"], "S-1-5-21-1-1001");
        let path = file.path().to_owned();
        drop(file);
        assert!(!path.exists());
    }

    #[test]
    fn an_existing_name_is_never_replaced() {
        let dir = ScratchDir::new();
        let path = dir.path().join(request_file_name());
        std::fs::write(&path, b"theirs").unwrap();
        assert!(ElevatedRequestFile::write_new(&path, b"ours").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
    }

    #[test]
    fn an_oversize_request_is_refused_before_writing() {
        let dir = ScratchDir::new();
        let body = "x".repeat(MAX_REQUEST_BYTES as usize);
        let err =
            ElevatedRequestFile::create_in(dir.path(), ElevatedKind::Action, caller(), 1, body)
                .unwrap_err();
        assert!(matches!(err, ElevatedActionError::Invalid(_)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_launch_is_hidden_and_quotes_its_arguments() {
        let dir = ScratchDir::new();
        let folder = dir.path().join("with space");
        std::fs::create_dir(&folder).unwrap();
        let file =
            ElevatedRequestFile::create_in(&folder, ElevatedKind::Action, caller(), 1, ()).unwrap();
        let launch = ElevatedHelperLauncher::new("agent.exe", ACTION_WAIT_LIMIT)
            .launch("elevated-action", &file);
        assert!(!launch.visible());
        assert_eq!(launch.program(), Path::new("agent.exe"));
        let expected = format!(
            "elevated-action --request \"{}\" --digest {}",
            file.path().display(),
            file.digest()
        );
        assert_eq!(launch.parameters(), expected);
    }

    #[test]
    fn every_exit_code_maps_to_its_error() {
        use ElevatedActionError as E;
        assert_eq!(E::from_exit_code(Some(0)), Ok(()));
        let expected = [
            (10, E::NotElevated),
            (11, E::Refused),
            (12, E::ServiceUnreachable),
            (13, E::ServiceRefused),
            (16, E::Expired),
        ];
        for (code, error) in expected {
            assert_eq!(E::from_exit_code(Some(code)), Err(error));
        }
        assert!(matches!(E::from_exit_code(Some(14)), Err(E::Failed(_))));
        assert!(matches!(
            E::from_exit_code(Some(15)),
            Err(E::Unavailable(_))
        ));
        assert!(matches!(E::from_exit_code(Some(17)), Err(E::Failed(_))));
        assert!(matches!(E::from_exit_code(None), Err(E::Failed(_))));
        for exit in HelperExit::ALL {
            let mapped = E::from_exit_code(Some(u32::from(exit.code())));
            assert_eq!(mapped.is_ok(), exit == HelperExit::Submitted, "{exit:?}");
        }
        assert_eq!(E::from(ElevationError::Cancelled), E::Cancelled);
    }
}
