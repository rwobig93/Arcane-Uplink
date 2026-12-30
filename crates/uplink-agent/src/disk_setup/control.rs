//! The agent's side: says what disk health is missing, starts
//! [`SETUP_UNIT`] and reads from systemd how it ends. Nothing is kept that a
//! restart of the agent would lose track of: the unit is the state.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use nix::unistd::{geteuid, User};
use parking_lot::Mutex;
use uplink_proto::agent::{
    DiskHealthSetupBlock as Block, DiskHealthSetupOutcome as Outcome, DiskHealthSetupView,
};
use uplink_proto::error::RemoteError;

use super::plan::{outcome_of, Host, Plan};
use super::{HELPER_SOCKET, SETUP_UNIT};
use crate::agent_pillar::DiskHealthSetupControl;
use crate::updates::install_linux::{
    runs_as_service_account, SystemdUnitStarter, UnitStarter, UnitState, UPDATE_UNIT,
};
use crate::updates::installer::InstallError;

#[derive(Debug, Default)]
struct Seen {
    /// A setup ran while this agent watched, so its success is news.
    ran: bool,
    refused: Option<Outcome>,
}

pub struct DiskHealthSetup {
    /// False for an agent polkit gives no right to start the unit.
    is_service: bool,
    root: PathBuf,
    units: Arc<dyn UnitStarter>,
    seen: Mutex<Seen>,
}

impl DiskHealthSetup {
    pub fn production() -> Arc<Self> {
        let user = User::from_uid(geteuid()).ok().flatten();
        Arc::new(Self {
            is_service: runs_as_service_account(user.as_ref().map(|user| user.name.as_str())),
            root: "/".into(),
            units: Arc::new(SystemdUnitStarter),
            seen: Mutex::default(),
        })
    }

    async fn read(&self) -> Result<DiskHealthSetupView, InstallError> {
        let socket = self.units.unit_file(HELPER_SOCKET).await?;
        let setup = self.units.unit_file(SETUP_UNIT).await?;
        let state = self.units.unit_state(SETUP_UNIT).await?;
        let mut plan = Plan::new(&Host::read(&self.root), &socket);
        let missing = !plan.is_done();
        if missing && plan.blocked.is_none() {
            plan.blocked = if !self.is_service || !setup.is_installed() {
                Some(Block::NotInstalled)
            } else if setup.is_masked() {
                Some(Block::HelperMasked)
            } else if self.units.unit_state(UPDATE_UNIT).await? == UnitState::Active {
                Some(Block::UpdateRunning)
            } else {
                None
            };
        }
        let mut seen = self.seen.lock();
        let last = match &state {
            UnitState::Active => {
                seen.ran = true;
                None
            }
            UnitState::Ended { .. } if missing && seen.refused.is_some() => seen.refused,
            UnitState::Ended { result, .. } if result == "success" => {
                (seen.ran && !missing).then_some(Outcome::Done)
            }
            UnitState::Ended { result, status } => missing.then(|| match result.as_str() {
                "exit-code" => outcome_of(*status),
                _ => Outcome::Failed,
            }),
        };
        Ok(DiskHealthSetupView {
            install_tool: plan.install_tool,
            repair_helper: plan.repair_helper,
            blocked: plan.blocked,
            commands: plan.commands,
            running: state == UnitState::Active,
            last,
        })
    }
}

#[async_trait]
impl DiskHealthSetupControl for DiskHealthSetup {
    async fn view(&self) -> Result<DiskHealthSetupView, RemoteError> {
        Ok(self.read().await.unwrap_or_else(|err| {
            tracing::debug!(%err, "systemd does not say how the disk health setup stands");
            DiskHealthSetupView {
                blocked: Some(Block::NotInstalled),
                ..DiskHealthSetupView::default()
            }
        }))
    }

    async fn start(&self) -> Result<DiskHealthSetupView, RemoteError> {
        let view = self.view().await?;
        let missing = view.install_tool || view.repair_helper;
        if view.running || view.blocked.is_some() || !missing {
            return Ok(view);
        }
        let refused = match self.units.start_unit(SETUP_UNIT).await {
            Ok(()) => None,
            Err(InstallError::NotAllowed(_)) => {
                tracing::warn!("the system does not let the service start {SETUP_UNIT}");
                Some(Outcome::NotAllowed)
            }
            Err(err) => {
                tracing::warn!(%err, "{SETUP_UNIT} did not start");
                Some(Outcome::Failed)
            }
        };
        *self.seen.lock() = Seen {
            ran: refused.is_none(),
            refused,
        };
        self.view().await
    }
}

#[cfg(test)]
mod tests {
    use super::super::plan::tests::{socket, system, turned_on};
    use super::*;
    use crate::updates::install_linux::UnitFile;

    struct FakeUnits {
        socket: Mutex<UnitFile>,
        setup: Mutex<UnitState>,
        update: UnitState,
        start: Result<(), InstallError>,
        started: Mutex<Vec<String>>,
    }

    fn ended(result: &str, status: i32) -> UnitState {
        UnitState::Ended {
            result: result.into(),
            status,
        }
    }

    #[async_trait]
    impl UnitStarter for FakeUnits {
        async fn start_unit(&self, unit: &str) -> Result<(), InstallError> {
            self.started.lock().push(unit.into());
            if self.start.is_ok() {
                *self.setup.lock() = UnitState::Active;
            }
            self.start.clone()
        }

        async fn unit_state(&self, unit: &str) -> Result<UnitState, InstallError> {
            Ok(match unit {
                SETUP_UNIT => self.setup.lock().clone(),
                UPDATE_UNIT => self.update.clone(),
                other => panic!("{other}"),
            })
        }

        async fn unit_file(&self, unit: &str) -> Result<UnitFile, InstallError> {
            Ok(match unit {
                HELPER_SOCKET => self.socket.lock().clone(),
                SETUP_UNIT => socket("loaded", "inactive", "static"),
                other => panic!("{other}"),
            })
        }
    }

    /// Debian with a stopped helper and `smartctl` installed.
    fn units() -> FakeUnits {
        FakeUnits {
            socket: Mutex::new(socket("loaded", "inactive", "disabled")),
            setup: Mutex::new(ended("success", 0)),
            update: ended("success", 0),
            start: Ok(()),
            started: Mutex::default(),
        }
    }

    fn setup(units: FakeUnits) -> (DiskHealthSetup, Arc<FakeUnits>, tempfile::TempDir) {
        let units = Arc::new(units);
        let system = system("ID=debian", &["usr/bin/apt-get", "usr/sbin/smartctl"]);
        let setup = DiskHealthSetup {
            is_service: true,
            root: system.path().into(),
            units: units.clone(),
            seen: Mutex::default(),
        };
        (setup, units, system)
    }

    #[tokio::test]
    async fn a_setup_runs_once_and_its_success_is_reported() {
        let (setup, units, _system) = setup(units());
        let before = setup.view().await.unwrap();
        assert!(before.repair_helper && !before.install_tool && !before.running);
        assert_eq!((before.blocked, before.last), (None, None));

        assert!(setup.start().await.unwrap().running);
        assert!(setup.start().await.unwrap().running);
        assert_eq!(*units.started.lock(), [SETUP_UNIT]);

        *units.socket.lock() = turned_on();
        *units.setup.lock() = ended("success", 0);
        let done = setup.view().await.unwrap();
        assert!(!done.running && !done.repair_helper && done.commands.is_empty());
        assert_eq!(done.last, Some(Outcome::Done));
        setup.start().await.unwrap();
        assert_eq!(units.started.lock().len(), 1, "nothing is missing");
    }

    #[tokio::test]
    async fn an_agent_that_restarts_finds_the_running_and_the_failed_setup() {
        let (setup, units, _system) = setup(FakeUnits {
            setup: Mutex::new(UnitState::Active),
            ..units()
        });
        assert!(setup.view().await.unwrap().running);
        for (result, status, outcome) in [
            ("exit-code", 10, Outcome::PackageManagerBusy),
            ("exit-code", 11, Outcome::DownloadFailed),
            ("exit-code", 1, Outcome::Failed),
            ("signal", 11, Outcome::Failed),
        ] {
            *units.setup.lock() = ended(result, status);
            let failed = setup.view().await.unwrap();
            assert_eq!(failed.last, Some(outcome), "{result} {status}");
        }
        *units.socket.lock() = turned_on();
        assert_eq!(setup.view().await.unwrap().last, None, "repaired by hand");
    }

    #[tokio::test]
    async fn nothing_starts_while_it_is_blocked() {
        let masked = Mutex::new(socket("masked", "inactive", "masked"));
        for (units, is_service, block) in [
            (
                FakeUnits {
                    update: UnitState::Active,
                    ..units()
                },
                true,
                Block::UpdateRunning,
            ),
            (
                FakeUnits {
                    socket: masked,
                    ..units()
                },
                true,
                Block::HelperMasked,
            ),
            (units(), false, Block::NotInstalled),
        ] {
            let (mut setup, units, _system) = setup(units);
            setup.is_service = is_service;
            let view = setup.start().await.unwrap();
            assert_eq!(view.blocked, Some(block));
            assert!(!view.running && units.started.lock().is_empty());
        }
    }

    #[tokio::test]
    async fn a_refused_start_is_reported() {
        for (error, outcome) in [
            (InstallError::NotAllowed("no".into()), Outcome::NotAllowed),
            (InstallError::Failed("no bus".into()), Outcome::Failed),
        ] {
            let (setup, _units, _system) = setup(FakeUnits {
                start: Err(error),
                ..units()
            });
            let view = setup.start().await.unwrap();
            assert_eq!((view.running, view.last), (false, Some(outcome)));
        }
    }
}
