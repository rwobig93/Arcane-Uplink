//! Desktop portals (`org.freedesktop.portal.*`), the way a sandboxed app asks the desktop for
//! what it cannot do itself. Only Linux has them; elsewhere every call reports no portal.
//!
//! Turning replies into answers is plain code, so it is tested on every OS.

/// Why the Background portal did not apply a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortalError {
    #[error("there is no portal for this on this system")]
    NoPortal,
    #[error("the portal did not answer in time")]
    Timeout,
    #[error("the request was refused")]
    Denied,
    #[error("{0}")]
    Failed(String),
}

/// The two settings that can ask for less motion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MotionSettings {
    /// `org.freedesktop.appearance` `reduced-motion`: 1 asks for less motion.
    pub reduced_motion: Option<u32>,
    /// `org.gnome.desktop.interface` `enable-animations`, which older portals only have.
    pub enable_animations: Option<bool>,
}

impl MotionSettings {
    /// `None` when neither setting could be read.
    pub fn prefers_reduced(self) -> Option<bool> {
        if self.reduced_motion == Some(1) {
            return Some(true);
        }
        self.enable_animations
            .map(|enabled| !enabled)
            .or(self.reduced_motion.map(|_| false))
    }
}

/// The answer of `RequestBackground`: whether the app now starts at sign-in. `response` is the
/// portal's own result code, `autostart` the value in its results.
pub fn autostart_answer(response: u32, autostart: Option<bool>) -> Result<bool, PortalError> {
    match response {
        0 => Ok(autostart.unwrap_or(false)),
        1 => Err(PortalError::Denied),
        other => Err(PortalError::Failed(format!(
            "the portal ended the request with code {other}"
        ))),
    }
}

/// The portals of the running session.
pub struct Portal;

#[cfg(target_os = "linux")]
mod dbus {
    use std::collections::HashMap;
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use zbus::export::futures_core::Stream;
    use zbus::fdo;
    use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};

    use super::{autostart_answer, MotionSettings, Portal, PortalError};

    const DESKTOP: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    /// The desktop may ask the user before it answers.
    const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
    /// Reading a setting holds up the caller.
    const SETTINGS_TIMEOUT: Duration = Duration::from_secs(1);

    impl Portal {
        /// Asks the desktop to start, or no longer start, `command` of this app at sign-in.
        /// Returns whether it starts at sign-in now.
        pub async fn request_autostart(
            enabled: bool,
            command: &[&str],
            reason: &str,
        ) -> Result<bool, PortalError> {
            tokio::time::timeout(REQUEST_TIMEOUT, background(enabled, command, reason))
                .await
                .unwrap_or(Err(PortalError::Timeout))
        }

        /// The desktop's motion preference. Blocks for a moment; runs on a thread of its own,
        /// so it may be called from inside an async runtime.
        pub fn prefers_reduced_motion() -> Option<bool> {
            std::thread::spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()?;
                runtime.block_on(async {
                    tokio::time::timeout(SETTINGS_TIMEOUT, motion_settings())
                        .await
                        .ok()?
                })
            })
            .join()
            .ok()??
            .prefers_reduced()
        }
    }

    fn error(error: zbus::Error) -> PortalError {
        // zbus reports the standard D-Bus error names as `FDO`, never as `MethodError`.
        match &error {
            zbus::Error::FDO(standard)
                if matches!(
                    **standard,
                    fdo::Error::ServiceUnknown(_)
                        | fdo::Error::UnknownInterface(_)
                        | fdo::Error::UnknownMethod(_)
                ) =>
            {
                PortalError::NoPortal
            }
            _ => PortalError::Failed(error.to_string()),
        }
    }

    async fn background(
        enabled: bool,
        command: &[&str],
        reason: &str,
    ) -> Result<bool, PortalError> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let connection = Connection::session()
            .await
            .map_err(|_| PortalError::NoPortal)?;
        let token = format!("arcane_uplink_{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let sender = connection
            .unique_name()
            .ok_or(PortalError::NoPortal)?
            .trim_start_matches(':')
            .replace('.', "_");
        // Listen before asking: the answer can arrive before the call returns.
        let request = Proxy::new(
            &connection,
            DESKTOP,
            format!("{PATH}/request/{sender}/{token}"),
            "org.freedesktop.portal.Request",
        )
        .await
        .map_err(error)?;
        let mut responses = request.receive_signal("Response").await.map_err(error)?;

        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("handle_token", Variant::from(token.as_str()));
        options.insert("reason", Variant::from(reason));
        options.insert("autostart", Variant::from(enabled));
        options.insert("commandline", Variant::from(command.to_vec()));
        let portal = Proxy::new(
            &connection,
            DESKTOP,
            PATH,
            "org.freedesktop.portal.Background",
        )
        .await
        .map_err(error)?;
        let _handle: OwnedObjectPath = portal
            .call("RequestBackground", &("", options))
            .await
            .map_err(error)?;

        let response = poll_fn(|cx| Pin::new(&mut responses).poll_next(cx))
            .await
            .ok_or_else(|| PortalError::Failed("the session bus closed".into()))?;
        let (code, results): (u32, HashMap<String, OwnedVariant>) =
            response.body().deserialize().map_err(error)?;
        let autostart = results
            .get("autostart")
            .and_then(|value| bool::try_from(&**value).ok());
        autostart_answer(code, autostart)
    }

    async fn motion_settings() -> Option<MotionSettings> {
        let connection = Connection::session().await.ok()?;
        let settings = Proxy::new(
            &connection,
            DESKTOP,
            PATH,
            "org.freedesktop.portal.Settings",
        )
        .await
        .ok()?;
        Some(MotionSettings {
            reduced_motion: read(&settings, "org.freedesktop.appearance", "reduced-motion")
                .await
                .and_then(|value| u32::try_from(unwrapped(&value)).ok()),
            enable_animations: read(
                &settings,
                "org.gnome.desktop.interface",
                "enable-animations",
            )
            .await
            .and_then(|value| bool::try_from(unwrapped(&value)).ok()),
        })
    }

    async fn read(settings: &Proxy<'_>, namespace: &str, key: &str) -> Option<OwnedVariant> {
        let args = (namespace, key);
        match settings.call("ReadOne", &args).await {
            Ok(value) => Some(value),
            // Portals before 1.17 only have `Read`, which wraps the value once more.
            Err(_) => settings.call("Read", &args).await.ok(),
        }
    }

    fn unwrapped<'a>(value: &'a Variant<'a>) -> &'a Variant<'a> {
        match value {
            Variant::Variant(inner) => unwrapped(inner),
            other => other,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_desktop_without_the_interface_has_no_portal() {
            let missing = zbus::Error::from(fdo::Error::UnknownMethod("No such interface".into()));
            assert_eq!(error(missing), PortalError::NoPortal);
            let other = zbus::Error::from(fdo::Error::AccessDenied("no".into()));
            assert!(matches!(error(other), PortalError::Failed(_)));
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Portal {
    pub async fn request_autostart(
        _enabled: bool,
        _command: &[&str],
        _reason: &str,
    ) -> Result<bool, PortalError> {
        Err(PortalError::NoPortal)
    }

    pub fn prefers_reduced_motion() -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_successful_request_that_says_so_starts_at_sign_in() {
        assert_eq!(autostart_answer(0, Some(true)), Ok(true));
        assert_eq!(autostart_answer(0, Some(false)), Ok(false));
        assert_eq!(autostart_answer(0, None), Ok(false));
        assert_eq!(autostart_answer(1, Some(true)), Err(PortalError::Denied));
        assert!(matches!(
            autostart_answer(2, None),
            Err(PortalError::Failed(_))
        ));
    }

    #[test]
    fn either_setting_can_ask_for_less_motion() {
        let settings = |reduced_motion, enable_animations| {
            MotionSettings {
                reduced_motion,
                enable_animations,
            }
            .prefers_reduced()
        };
        assert_eq!(settings(Some(1), Some(true)), Some(true));
        assert_eq!(settings(Some(0), Some(false)), Some(true));
        assert_eq!(settings(None, Some(false)), Some(true));
        assert_eq!(settings(None, Some(true)), Some(false));
        assert_eq!(settings(Some(0), None), Some(false));
        assert_eq!(settings(None, None), None);
    }
}
