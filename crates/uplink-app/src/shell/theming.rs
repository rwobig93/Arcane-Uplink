//! Theme registry assembly and the user-theme directory watch.

use iced::Subscription;
use tokio::sync::mpsc;

use super::bridge::ReceiverSlot;
use crate::theme::{ThemeLoader, ThemeRegistry, ThemeReload, ThemeWatcher};

pub struct ThemeSource {
    loader: Option<ThemeLoader>,
    reload: ReceiverSlot<ThemeReload>,
    _watcher: Option<ThemeWatcher>,
}

impl ThemeSource {
    /// Starts watching `<config dir>/themes`. A missing config dir or a failed watch leaves the
    /// builtin themes in place without live reload.
    pub fn start() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let loader = ThemeLoader::for_app();
        let watcher = loader.as_ref().and_then(|loader| {
            ThemeWatcher::start(loader.dir(), tx)
                .map_err(|err| tracing::warn!(%err, "theme directory watch unavailable"))
                .ok()
        });
        Self {
            loader,
            reload: ReceiverSlot::new(rx),
            _watcher: watcher,
        }
    }

    /// Builtin themes only, no watch.
    pub fn detached() -> Self {
        Self {
            loader: None,
            reload: ReceiverSlot::new(mpsc::unbounded_channel().1),
            _watcher: None,
        }
    }

    /// Builtin themes plus whatever valid custom themes are on disk right now.
    pub fn registry(&self) -> ThemeRegistry {
        let mut registry = ThemeRegistry::builtin();
        if let Some(loader) = &self.loader {
            let report = loader.load(&registry);
            registry.set_custom(report);
        }
        registry
    }

    pub fn subscription(&self) -> Subscription<ThemeReload> {
        self.reload.subscription()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_always_has_the_default_theme() {
        assert!(ThemeSource::detached()
            .registry()
            .contains(crate::theme::DEFAULT_THEME_ID));
    }
}
