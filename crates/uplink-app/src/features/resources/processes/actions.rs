//! The right-click menu of a process row and the actions it starts.

use std::path::PathBuf;

use uplink_core::entity_policy::Verdict;
use uplink_proto::actions::KillMode;
use uplink_proto::resources::ProcessStats;

use crate::entity::{ActionPlan, Approval, EntityTarget, EntityVerb};
use crate::kit::context_menu::{ContextMenu, MenuEntry, MenuItem};
use crate::kit::icon::Icon;
use crate::shell::entity_menu::EntityAction;

const NO_PATH: &str = "The location of this process is not known";
const NEEDS_APPROVAL: &str = "Needs administrator approval";

/// What a menu item does: a shell action (copy, reveal) or a change run through the page's
/// action flow.
#[derive(Debug, Clone, PartialEq)]
pub enum ProcessMenuAction {
    Shell(EntityAction),
    Run {
        target: EntityTarget,
        verb: EntityVerb,
    },
}

/// Maps a process to its menu. Pages that list processes elsewhere can reuse it.
pub struct ProcessMenu;

impl ProcessMenu {
    /// How a process is ended on this operating system: Windows has no graceful signal.
    pub fn kill_mode(windows: bool) -> KillMode {
        if windows {
            KillMode::Force
        } else {
            KillMode::Graceful
        }
    }

    /// The menu for `stats`; `plan` says how each change would run, so unavailable or refused
    /// changes show disabled with the reason.
    pub fn build(
        stats: &ProcessStats,
        kill: KillMode,
        plan: impl Fn(&EntityTarget, &EntityVerb) -> ActionPlan,
    ) -> ContextMenu<ProcessMenuAction> {
        let shell = |label: &str, action: EntityAction| {
            MenuItem::new(label, ProcessMenuAction::Shell(action))
        };
        let copy = |label: &str, text: String, what: &'static str| {
            shell(label, EntityAction::CopyText { text, label: what }).icon(Icon::Copy)
        };
        let path = stats.exe_path.as_deref().filter(|p| !p.is_empty());
        let without_path = |item: MenuItem<ProcessMenuAction>| {
            if path.is_some() {
                item
            } else {
                item.enabled(false).hint(NO_PATH)
            }
        };

        let detail = path.map_or_else(|| format!("Process {}", stats.pid), str::to_owned);
        let mut menu = ContextMenu::new().header(format!("{}\n{detail}", stats.name));
        menu.push(MenuEntry::Item(copy(
            "Copy name",
            stats.name.clone(),
            "name",
        )));
        menu.push(MenuEntry::Item(copy(
            "Copy PID",
            stats.pid.to_string(),
            "PID",
        )));
        menu.push(MenuEntry::Item(without_path(copy(
            "Copy path",
            path.unwrap_or_default().to_owned(),
            "path",
        ))));
        menu.push(MenuEntry::Item(without_path(
            shell(
                "Open file location",
                EntityAction::RevealInFolder(PathBuf::from(path.unwrap_or_default())),
            )
            .icon(Icon::FileText),
        )));
        menu.push(MenuEntry::Separator);

        let process = EntityTarget::from_process_stats(stats);
        menu.push(MenuEntry::Item(Self::change(
            "End process",
            Icon::X,
            process,
            EntityVerb::EndProcess(kill),
            &plan,
        )));
        if let Some(service) = stats.service.as_deref().filter(|s| !s.is_empty()) {
            let target = EntityTarget::Service {
                name: service.to_owned(),
                display_name: service.to_owned(),
            };
            menu.push(MenuEntry::Item(Self::change(
                "Stop service",
                Icon::Square,
                target.clone(),
                EntityVerb::StopService,
                &plan,
            )));
            menu.push(MenuEntry::Item(Self::change(
                "Restart service",
                Icon::History,
                target,
                EntityVerb::RestartService,
                &plan,
            )));
        }
        menu.fit_width()
    }

    /// A destructive item: disabled with the plan's reason when it cannot run, otherwise
    /// marked when the system will ask for approval.
    fn change(
        label: &str,
        icon: Icon,
        target: EntityTarget,
        verb: EntityVerb,
        plan: &impl Fn(&EntityTarget, &EntityVerb) -> ActionPlan,
    ) -> MenuItem<ProcessMenuAction> {
        let plan = plan(&target, &verb);
        let item = MenuItem::new(label, ProcessMenuAction::Run { target, verb })
            .icon(icon)
            .danger(true);
        if let Verdict::Denied { reason } = &plan.verdict {
            return item.enabled(false).hint(reason.clone());
        }
        match (&plan.route, plan.approval) {
            (crate::entity::Route::Unavailable { reason }, _) => {
                item.enabled(false).hint(reason.clone())
            }
            (_, Approval::None) => item,
            _ => item.hint(NEEDS_APPROVAL),
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::actions::ProcessStart;

    use super::*;
    use crate::entity::Route;
    use crate::features::resources::processes::sort::tests::process;

    fn plan(route: Route, approval: Approval) -> ActionPlan {
        ActionPlan {
            route,
            verdict: Verdict::Allowed,
            approval,
        }
    }

    fn open(_: &EntityTarget, _: &EntityVerb) -> ActionPlan {
        plan(Route::Local, Approval::None)
    }

    fn item<'a>(
        menu: &'a ContextMenu<ProcessMenuAction>,
        label: &str,
    ) -> Option<&'a MenuItem<ProcessMenuAction>> {
        menu.entries().iter().find_map(|entry| match entry {
            MenuEntry::Item(item) if item.label == label => Some(item),
            _ => None,
        })
    }

    #[test]
    fn a_row_without_a_path_disables_copy_path_and_open_location() {
        let menu = ProcessMenu::build(&process(4), KillMode::Force, open);
        for label in ["Copy path", "Open file location"] {
            let item = item(&menu, label).unwrap();
            assert!(!item.enabled, "{label}");
            assert_eq!(item.hint.as_deref(), Some(NO_PATH));
        }
        assert!(item(&menu, "Copy name").unwrap().enabled);
        assert!(item(&menu, "Copy PID").unwrap().enabled);
    }

    #[test]
    fn a_row_with_a_path_enables_both() {
        let stats = ProcessStats {
            exe_path: Some("C:\\a\\x.exe".into()),
            ..process(4)
        };
        let menu = ProcessMenu::build(&stats, KillMode::Force, open);
        assert!(item(&menu, "Copy path").unwrap().enabled);
        assert!(item(&menu, "Open file location").unwrap().enabled);
    }

    #[test]
    fn a_service_row_offers_stop_and_restart() {
        let plain = ProcessMenu::build(&process(4), KillMode::Force, open);
        assert!(item(&plain, "Stop service").is_none());
        assert!(item(&plain, "Restart service").is_none());

        let stats = ProcessStats {
            service: Some("Spooler".into()),
            ..process(4)
        };
        let menu = ProcessMenu::build(&stats, KillMode::Force, open);
        let stop = item(&menu, "Stop service").unwrap();
        assert_eq!(
            stop.action,
            ProcessMenuAction::Run {
                target: EntityTarget::Service {
                    name: "Spooler".into(),
                    display_name: "Spooler".into(),
                },
                verb: EntityVerb::StopService,
            }
        );
        assert!(item(&menu, "Restart service").unwrap().enabled);
    }

    #[test]
    fn an_unavailable_plan_shows_the_item_disabled_with_its_reason() {
        let refuse = |_: &EntityTarget, _: &EntityVerb| {
            plan(
                Route::Unavailable {
                    reason: "The service is not running".into(),
                },
                Approval::None,
            )
        };
        let menu = ProcessMenu::build(&process(4), KillMode::Force, refuse);
        let end = item(&menu, "End process").unwrap();
        assert!(!end.enabled);
        assert_eq!(end.hint.as_deref(), Some("The service is not running"));
    }

    #[test]
    fn a_denied_verdict_disables_with_the_policy_reason() {
        let deny = |_: &EntityTarget, _: &EntityVerb| ActionPlan {
            route: Route::Agent,
            verdict: Verdict::denied("Windows needs this process"),
            approval: Approval::None,
        };
        let menu = ProcessMenu::build(&process(4), KillMode::Force, deny);
        let end = item(&menu, "End process").unwrap();
        assert!(!end.enabled);
        assert_eq!(end.hint.as_deref(), Some("Windows needs this process"));
    }

    #[test]
    fn a_change_that_needs_approval_stays_enabled_and_says_so() {
        let ask =
            |_: &EntityTarget, _: &EntityVerb| plan(Route::ElevatedHelper, Approval::UacConsent);
        let menu = ProcessMenu::build(&process(4), KillMode::Force, ask);
        let end = item(&menu, "End process").unwrap();
        assert!(end.enabled);
        assert_eq!(end.hint.as_deref(), Some(NEEDS_APPROVAL));
    }

    #[test]
    fn the_end_target_carries_pid_epoch_start_and_name() {
        let stats = ProcessStats {
            start_time_ticks: 1_700_000_000,
            ..process(4)
        };
        let menu = ProcessMenu::build(&stats, ProcessMenu::kill_mode(false), open);
        let ProcessMenuAction::Run { target, verb } = &item(&menu, "End process").unwrap().action
        else {
            panic!("End process runs a change");
        };
        let EntityTarget::Process(process) = target else {
            panic!("a process target");
        };
        assert_eq!(process.pid, 4);
        assert_eq!(process.start, ProcessStart::EpochSeconds(1_700_000_000));
        assert_eq!(process.name, "proc");
        assert_eq!(*verb, EntityVerb::EndProcess(KillMode::Graceful));
    }

    #[test]
    fn no_menu_item_is_ever_hidden_and_the_menu_has_no_stray_separator() {
        let menu = ProcessMenu::build(&process(4), KillMode::Force, open);
        let entries = menu.entries();
        assert!(!matches!(entries.last(), Some(MenuEntry::Separator)));
        assert!(matches!(entries.first(), Some(MenuEntry::Header(_))));
    }
}
