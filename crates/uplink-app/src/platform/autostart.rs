//! Platform integration: launch at login. The entry starts the app with `--autostart`, which
//! keeps the main window in the tray.

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

use crate::shell::startup::AUTOSTART_ARG;

const APP_NAME: &str = "Arcane Uplink";

#[derive(Debug, thiserror::Error)]
pub enum AutostartError {
    #[error("cannot resolve the executable path: {0}")]
    Path(#[from] std::io::Error),
    #[error("autostart: {0}")]
    Platform(#[from] auto_launch::Error),
    #[error("executable path is not valid UTF-8")]
    NotUtf8,
}

/// Enable, disable and query the login entry for the running executable.
pub struct Autostart {
    entry: AutoLaunch,
}

impl Autostart {
    pub fn new() -> Result<Self, AutostartError> {
        let exe = std::env::current_exe()?;
        let path = exe.to_str().ok_or(AutostartError::NotUtf8)?;
        let entry = AutoLaunchBuilder::new()
            .set_app_name(APP_NAME)
            .set_app_path(path)
            .set_args(&[AUTOSTART_ARG])
            .build()?;
        Ok(Self { entry })
    }

    pub fn is_enabled(&self) -> Result<bool, AutostartError> {
        Ok(self.entry.is_enabled()?)
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), AutostartError> {
        if enabled {
            self.entry.enable()?;
        } else {
            self.entry.disable()?;
        }
        Ok(())
    }
}
