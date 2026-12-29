use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::model::UiConfig;

pub const FILE_NAME: &str = "ui.json";

/// File persistence for [`UiConfig`].
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Store under the per-user app config directory.
    pub fn default_location() -> Option<Self> {
        uplink_host::paths::app_config_dir().map(|dir| Self::new(dir.join(FILE_NAME)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing file yields defaults. A value that cannot be read yields the default for its
    /// field only; a file that is not a JSON object yields all defaults. Either way the file is
    /// kept as `ui.json.bad` before anything is saved over it.
    pub fn load(&self) -> UiConfig {
        let Ok(bytes) = fs::read(&self.path) else {
            return UiConfig::default();
        };
        let config = match serde_json::from_slice::<UiConfig>(&bytes) {
            Ok(config) => config,
            Err(err) => {
                let mut bad = self.path.clone().into_os_string();
                bad.push(".bad");
                let bad = PathBuf::from(bad);
                let Ok(fields) = serde_json::from_slice(&bytes) else {
                    tracing::warn!(path = %self.path.display(), %err, "ui config unreadable, using defaults");
                    let _ = fs::rename(&self.path, bad);
                    return UiConfig::default();
                };
                let (config, unreadable) = UiConfig::from_readable_fields(fields);
                tracing::warn!(path = %self.path.display(), %err, ?unreadable, "ui config partly unreadable");
                if let Err(err) = fs::copy(&self.path, &bad) {
                    tracing::warn!(path = %bad.display(), %err, "ui config not copied aside");
                }
                config
            }
        };
        config.log_invalid_lookup_templates();
        config
    }

    /// Writes a temp file beside the target, then renames it into place.
    pub fn save(&self, config: &UiConfig) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let json = serde_json::to_vec_pretty(config).map_err(io::Error::other)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }
}
