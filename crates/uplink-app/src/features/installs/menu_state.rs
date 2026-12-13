//! Opening a right-click menu on the Software pages: what was clicked, the availability checks
//! that run before the menu shows, and the popup the shell displays.

use std::collections::HashMap;

use uplink_host::shell_actions::ShellActions;
use uplink_proto::installs::{InstallEvent, PackageRecord, ReliabilityEvent};

use super::detail::Detail;
use super::lib::menus::{
    FieldMenu, InstallEventMenu, MenuAction, MenuFacts, PackageMenu, ReliabilityMenu,
};
use super::Message;
use crate::features::FeatureMessage;
use crate::kit::context_area::ContextTrigger;
use crate::kit::context_menu::ContextMenu;
use crate::platform::uninstall::UninstallEnv;
use crate::shell::app::Message as ShellMessage;

/// The record or field a menu was opened on. Owned, so a reload while the menu is open does not
/// change what its items act on.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuTarget {
    Package(PackageRecord),
    Install(InstallEvent),
    Reliability(ReliabilityEvent),
    Field { label: String, value: String },
}

impl MenuTarget {
    fn title(&self) -> String {
        match self {
            Self::Package(record) => record.name.clone(),
            Self::Install(event) => event.package.name.clone(),
            Self::Reliability(event) => event.app_name.clone(),
            Self::Field { label, .. } => label.clone(),
        }
    }

    /// The paths the menu offers to open, which are checked before it shows.
    pub fn paths(&self, env: &dyn UninstallEnv) -> Vec<String> {
        match self {
            Self::Package(record) => PackageMenu::paths(record, env),
            Self::Install(event) => InstallEventMenu::paths(event, env),
            Self::Reliability(event) => ReliabilityMenu::paths(event),
            Self::Field { .. } => Vec::new(),
        }
    }

    /// The dialog "Show details" opens.
    pub fn detail(&self) -> Option<Detail> {
        match self {
            Self::Package(record) => Some(Detail::Package(record.clone())),
            Self::Install(event) => Some(Detail::Install(event.clone())),
            Self::Reliability(event) => Some(Detail::Reliability(event.clone())),
            Self::Field { .. } => None,
        }
    }

    /// The application identity of a reliability record, used to find its package.
    pub fn app_identity(&self) -> Option<&str> {
        match self {
            Self::Reliability(event) => event.app_identity_id.as_deref(),
            _ => None,
        }
    }

    /// The popup for this target. Page actions come back to the Software screen with the
    /// target; shell actions run in the shell.
    pub fn menu(&self, facts: &MenuFacts<'_>) -> ContextMenu<ShellMessage> {
        let entries = match self {
            Self::Package(record) => PackageMenu::for_record(record, facts),
            Self::Install(event) => InstallEventMenu::for_event(event, facts),
            Self::Reliability(event) => ReliabilityMenu::for_event(event, facts),
            Self::Field { label, value } => FieldMenu::for_field(label, value),
        };
        let mut menu = ContextMenu::new().header(self.title());
        for entry in entries {
            menu.push(entry);
        }
        let target = self.clone();
        menu.fit_width().map(move |action| match action {
            MenuAction::Shell(action) => ShellMessage::EntityAction(action),
            MenuAction::Page(action) => {
                ShellMessage::Feature(Box::new(FeatureMessage::Installs(Message::Menu {
                    target: Box::new(target.clone()),
                    action,
                })))
            }
        })
    }
}

/// A menu request whose availability checks finished.
#[derive(Debug, Clone)]
pub struct MenuReady {
    pub target: MenuTarget,
    pub trigger: ContextTrigger,
    /// Whether each checked path exists.
    pub paths: HashMap<String, bool>,
}

impl MenuReady {
    /// Checks off the UI thread that the paths the menu offers to open still exist.
    pub async fn check(target: MenuTarget, trigger: ContextTrigger, paths: Vec<String>) -> Self {
        let mut found = HashMap::with_capacity(paths.len());
        for path in paths {
            let exists = ShellActions::is_available_async(path.clone()).await;
            found.insert(path, exists);
        }
        Self {
            target,
            trigger,
            paths: found,
        }
    }
}
