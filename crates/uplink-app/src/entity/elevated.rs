//! One privileged entity action through a UAC prompt: the request is written
//! for `uplink-agent elevated-action`, which submits it to the service with
//! its own elevated token. The app then follows the job with the watch token
//! it minted here.

use std::path::PathBuf;

use uplink_proto::actions::{ActCommand, WatchToken};
use uplink_proto::elevated::{ActionBody, ElevatedKind, RequestedBy, ACTION_SUBCOMMAND};

use crate::platform::elevated_request::{
    request_folder, requested_by, ElevatedActionError, ElevatedHelperLauncher, ElevatedRequestFile,
    ElevatedStarter, UacStarter, ACTION_WAIT_LIMIT,
};

/// Submits one action with administrator approval.
pub trait ActionElevator: Send + Sync {
    /// Blocks until the prompt is answered and the helper exits; call it
    /// from a worker thread, never the UI thread.
    fn submit(&self, command: ActCommand) -> Result<WatchToken, ElevatedActionError>;
}

/// The per-action UAC helper.
pub struct ElevatedActionLauncher<S = UacStarter> {
    launcher: ElevatedHelperLauncher,
    starter: S,
    folder: PathBuf,
    requested_by: RequestedBy,
}

impl ElevatedActionLauncher<UacStarter> {
    /// The helper installed beside this app, writing to the Windows temp
    /// folder. Fails off Windows or when the agent is not installed.
    pub fn for_this_app() -> Result<Self, ElevatedActionError> {
        Ok(Self::new(
            ElevatedHelperLauncher::beside_this_app(ACTION_WAIT_LIMIT)?,
            UacStarter,
            request_folder()?,
            requested_by()?,
        ))
    }
}

impl<S: ElevatedStarter> ElevatedActionLauncher<S> {
    pub fn new(
        launcher: ElevatedHelperLauncher,
        starter: S,
        folder: PathBuf,
        requested_by: RequestedBy,
    ) -> Self {
        Self {
            launcher,
            starter,
            folder,
            requested_by,
        }
    }
}

impl<S: ElevatedStarter> ActionElevator for ElevatedActionLauncher<S> {
    fn submit(&self, command: ActCommand) -> Result<WatchToken, ElevatedActionError> {
        command
            .check_limits()
            .map_err(|failure| ElevatedActionError::Invalid(failure.message))?;
        let watch = WatchToken::generate();
        let created_at_ms =
            i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
                .unwrap_or(i64::MAX);
        let request = ElevatedRequestFile::create_in(
            &self.folder,
            ElevatedKind::Action,
            self.requested_by.clone(),
            created_at_ms,
            ActionBody {
                watch: watch.clone(),
                command,
            },
        )?;
        self.launcher
            .run(&self.starter, ACTION_SUBCOMMAND, &request)
            .map(|()| watch)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::Duration;

    use uplink_proto::actions::DeletePaths;
    use uplink_proto::elevated::ElevatedEnvelope;

    use super::*;
    use crate::platform::elevated_request::test_support::ScratchDir;
    use crate::platform::elevation::ElevatedLaunch;

    /// Answers with a fixed result and records what the helper would read.
    struct FakeStarter {
        result: Result<Option<u32>, ElevatedActionError>,
        seen: Mutex<Vec<(ElevatedLaunch, Vec<u8>)>>,
    }

    impl FakeStarter {
        fn new(result: Result<Option<u32>, ElevatedActionError>) -> Self {
            Self {
                result,
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl ElevatedStarter for FakeStarter {
        fn run(
            &self,
            launch: &ElevatedLaunch,
            _wait_limit: Duration,
        ) -> Result<Option<u32>, ElevatedActionError> {
            let request = std::fs::read_dir(request_dir(launch))
                .unwrap()
                .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
                .next()
                .unwrap_or_default();
            self.seen.lock().unwrap().push((launch.clone(), request));
            self.result.clone()
        }
    }

    fn request_dir(launch: &ElevatedLaunch) -> PathBuf {
        let parameters = launch.parameters();
        let path = parameters
            .split(" --request ")
            .nth(1)
            .and_then(|rest| rest.split(" --digest ").next())
            .unwrap();
        Path::new(path.trim_matches('"'))
            .parent()
            .unwrap()
            .to_owned()
    }

    fn launcher(dir: &ScratchDir, starter: FakeStarter) -> ElevatedActionLauncher<FakeStarter> {
        ElevatedActionLauncher::new(
            ElevatedHelperLauncher::new("uplink-agent.exe", ACTION_WAIT_LIMIT),
            starter,
            dir.path().to_owned(),
            RequestedBy {
                sid: "S-1-5-21-1-1001".into(),
                pid: 9,
            },
        )
    }

    fn delete() -> ActCommand {
        ActCommand::DeletePaths(DeletePaths {
            paths: vec![r"D:\a".into()],
            acknowledge_warning: false,
        })
    }

    #[test]
    fn a_submitted_request_returns_the_token_it_carried() {
        let dir = ScratchDir::new();
        let elevator = launcher(&dir, FakeStarter::new(Ok(Some(0))));
        let token = elevator.submit(delete()).unwrap();
        let seen = elevator.starter.seen.lock().unwrap();
        let (launch, bytes) = &seen[0];
        assert!(launch
            .parameters()
            .starts_with("elevated-action --request "));
        let sent: ElevatedEnvelope<ActionBody> = serde_json::from_slice(bytes).unwrap();
        assert_eq!(sent.body.watch, token);
        assert_eq!(sent.body.command, delete());
        assert_eq!(sent.kind, ElevatedKind::Action);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_request_is_deleted_after_failure_and_cancel() {
        for result in [
            Ok(Some(11)),
            Ok(Some(13)),
            Err(ElevatedActionError::Cancelled),
            Err(ElevatedActionError::TimedOut),
        ] {
            let dir = ScratchDir::new();
            let elevator = launcher(&dir, FakeStarter::new(result.clone()));
            let err = elevator.submit(delete()).unwrap_err();
            if let Err(expected) = result {
                assert_eq!(err, expected);
            }
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn an_invalid_command_never_prompts() {
        let dir = ScratchDir::new();
        let elevator = launcher(&dir, FakeStarter::new(Ok(Some(0))));
        let empty = ActCommand::DeletePaths(DeletePaths {
            paths: Vec::new(),
            acknowledge_warning: false,
        });
        assert!(matches!(
            elevator.submit(empty),
            Err(ElevatedActionError::Invalid(_))
        ));
        assert!(elevator.starter.seen.lock().unwrap().is_empty());
    }
}
