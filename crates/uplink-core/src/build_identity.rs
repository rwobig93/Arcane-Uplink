//! The names a build uses on the machine it runs on: folders, pipes, ids and
//! trace sessions. A development build has its own set, so it can run beside
//! an installed Arcane Uplink without reading, changing or stopping it.
//!
//! The choice is made at compile time only: development with
//! `debug_assertions` or the `dev-identity` feature, installed otherwise.
//! Nothing at run time can change it, because the names also decide which
//! servers the app trusts. The development names are not compiled into a
//! shipped binary; `scripts/ci/release-markers.txt` makes the release guard
//! fail on one that contains them.

/// One complete set of names. [`BuildIdentity::current`] is this build's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildIdentity {
    dev: bool,
    /// Per-user settings and cache folders, the single-instance socket and
    /// the Windows notification id.
    pub app_id: &'static str,
    /// How the name of the Start Menu shortcut carrying `app_id` starts.
    pub shortcut_prefix: &'static str,
    /// Folder of the per-user logs in `%LOCALAPPDATA%`.
    pub windows_log_folder: &'static str,
    /// Folder of the per-user logs in `$XDG_STATE_HOME`.
    pub linux_log_folder: &'static str,
    /// Default agent endpoint on Windows.
    pub pipe_name: &'static str,
    /// Default agent endpoint elsewhere.
    pub socket_path: &'static str,
    /// ETW session of the network collector. Starting one stops a running
    /// session with the same name.
    pub etw_session: &'static str,
}

impl BuildIdentity {
    /// The names every packaged build uses. Installed copies hold data and
    /// registrations under them, so they must never change.
    pub const INSTALLED: Self = Self {
        dev: false,
        app_id: "dev.arcaneuplink.app",
        shortcut_prefix: "Arcane Uplink",
        windows_log_folder: "ArcaneUplink",
        linux_log_folder: "arcane-uplink",
        pipe_name: r"\\.\pipe\arcane-uplink",
        socket_path: "/run/arcane-uplink/agent.sock",
        etw_session: "ArcaneUplink-Net",
    };

    #[cfg(any(debug_assertions, feature = "dev-identity", test))]
    const DEV: Self = Self {
        dev: true,
        app_id: "dev.arcaneuplink.app-dev",
        shortcut_prefix: "Arcane Uplink Dev",
        windows_log_folder: "ArcaneUplink-Dev",
        linux_log_folder: "arcane-uplink-dev",
        pipe_name: r"\\.\pipe\arcane-uplink-dev",
        socket_path: "/run/arcane-uplink-dev/agent.sock",
        etw_session: "ArcaneUplink-Net-Dev",
    };

    /// The identity of this build.
    #[cfg(any(debug_assertions, feature = "dev-identity"))]
    pub const fn current() -> &'static Self {
        &Self::DEV
    }

    /// The identity of this build.
    #[cfg(not(any(debug_assertions, feature = "dev-identity")))]
    pub const fn current() -> &'static Self {
        &Self::INSTALLED
    }

    /// Whether this is a development build's identity.
    pub const fn is_dev(&self) -> bool {
        self.dev
    }

    /// Default agent endpoint for the current OS.
    pub const fn endpoint(&self) -> &'static str {
        if cfg!(windows) {
            self.pipe_name
        } else {
            self.socket_path
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_MANIFEST: &str = include_str!("../../uplink-app/Cargo.toml");

    fn names(identity: &BuildIdentity) -> [&'static str; 7] {
        [
            identity.app_id,
            identity.shortcut_prefix,
            identity.windows_log_folder,
            identity.linux_log_folder,
            identity.pipe_name,
            identity.socket_path,
            identity.etw_session,
        ]
    }

    #[test]
    fn the_installed_names_never_change() {
        assert_eq!(
            names(&BuildIdentity::INSTALLED),
            [
                "dev.arcaneuplink.app",
                "Arcane Uplink",
                "ArcaneUplink",
                "arcane-uplink",
                r"\\.\pipe\arcane-uplink",
                "/run/arcane-uplink/agent.sock",
                "ArcaneUplink-Net",
            ]
        );
        assert!(!BuildIdentity::INSTALLED.is_dev());
    }

    #[test]
    fn the_installed_app_id_is_the_packaged_identifier() {
        let identifier = APP_MANIFEST
            .lines()
            .find_map(|line| line.strip_prefix("identifier = "))
            .expect("the packager metadata names an identifier");
        assert_eq!(
            identifier.trim().trim_matches('"'),
            BuildIdentity::INSTALLED.app_id
        );
    }

    #[test]
    fn every_dev_name_differs_from_the_installed_one() {
        let pairs = names(&BuildIdentity::DEV)
            .into_iter()
            .zip(names(&BuildIdentity::INSTALLED));
        for (dev, installed) in pairs {
            assert!(!dev.eq_ignore_ascii_case(installed), "{dev}");
        }
        assert!(BuildIdentity::DEV.is_dev());
    }

    #[test]
    fn the_identity_follows_the_build_flags() {
        let dev = cfg!(any(debug_assertions, feature = "dev-identity"));
        assert_eq!(BuildIdentity::current().is_dev(), dev);
    }

    #[test]
    fn the_release_guard_knows_a_dev_name_of_each_binary() {
        let markers: Vec<&str> = include_str!("../../../scripts/ci/release-markers.txt")
            .lines()
            .map(str::trim)
            .collect();
        for name in [
            BuildIdentity::DEV.app_id,
            BuildIdentity::DEV.linux_log_folder,
        ] {
            assert!(markers.contains(&name), "{name}");
        }
        for name in [BuildIdentity::DEV.pipe_name, BuildIdentity::DEV.socket_path] {
            assert!(
                name.contains(BuildIdentity::DEV.linux_log_folder),
                "the agent marker must occur in {name}"
            );
        }
    }
}
