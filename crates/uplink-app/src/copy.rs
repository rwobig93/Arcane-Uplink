//! Wording that more than one screen shows.
//!
//! Single-use text stays next to its view. Add a phrase here once two or more
//! features need it, so the same concept always reads the same way. See
//! `docs/development/ui-text-style.md`.

use uplink_proto::events::{Criticality, EventKind, ExclusionSubject, HardwareClass};
use uplink_proto::reachability::ReachabilityEventKind;

/// Shown for a connection-dependent screen when the service is unreachable. The banner names the
/// cause, so this does not guess one.
pub const SERVICE_NEEDED_ACTION: &str = "The main window says how to fix this.";

/// Button label for taking the current position from the operating system.
pub const USE_CURRENT_LOCATION: &str = "Use my current location";

/// Name of the rendering backend setting.
pub const GRAPHICS_MODE: &str = "Graphics mode";

/// Message when the app has no connection to the service.
pub const NOT_CONNECTED: &str =
    "Not connected to the Arcane Uplink service. The main window says how to fix this.";

/// Message when the service refuses a change for lack of permission. On
/// Windows the refused changes need an elevated app; on Linux they need
/// socket-group membership and, for service-wide settings, an approved
/// polkit prompt.
pub fn permission_denied() -> &'static str {
    if cfg!(windows) {
        "You do not have permission to do this. Run Arcane Uplink as administrator and try again."
    } else {
        "You do not have permission to do this. Check that your account is in the arcane-uplink \
         group, approve the system prompt if one appears, and try again."
    }
}

/// Where the user is pointed when the Linux authorization service is the cause of a refusal.
const LINUX_PERMISSION_HELP: &str =
    "See \"Permission errors on Linux\" in the troubleshooting guide.";

/// Message when the Linux authorization service (polkit) refused a change to an action the
/// account is expected to be allowed.
pub fn authorization_refused(action: &str) -> String {
    format!(
        "The system's authorization service refused this change ({action}). \
         {LINUX_PERMISSION_HELP}"
    )
}

/// Message when the Linux authorization service could not be reached or did not answer.
pub fn authorization_unavailable() -> String {
    format!(
        "The system's authorization service could not be reached, so this change was not \
         allowed. {LINUX_PERMISSION_HELP}"
    )
}

/// Message when the service could not tell which program asked for the change.
pub fn caller_unidentified() -> String {
    format!(
        "The service could not identify the program that asked for this change. Restart Arcane \
         Uplink and try again. {LINUX_PERMISSION_HELP}"
    )
}

/// Title for an empty or error state on a screen that needs the service.
pub fn service_needed(feature: &str) -> String {
    format!("{feature} need the Arcane Uplink service")
}

/// [`service_needed`] for a feature named by a singular noun.
pub fn service_needed_singular(feature: &str) -> String {
    format!("{feature} needs the Arcane Uplink service")
}

/// Message when the connected service does not offer a feature.
pub fn feature_unsupported(feature: &str) -> String {
    format!("This version of the service does not provide {feature}. Update the service.")
}

/// Display name of a widget window mode, on the Widgets page and in a widget's menu.
pub fn widget_mode_label(mode: uplink_host::widgets::WidgetMode) -> &'static str {
    use uplink_host::widgets::WidgetMode;
    match mode {
        WidgetMode::Window => "Window",
        WidgetMode::AlwaysOnTop => "Always on top",
        WidgetMode::OnDesktop => "On desktop",
        WidgetMode::Dock => "Docked at top",
    }
}

/// Display names for the event criticality levels, lowest first.
pub struct CriticalityLabels;

impl CriticalityLabels {
    pub const ALL: [Criticality; 4] = Criticality::ALL;

    pub fn name(criticality: Criticality) -> &'static str {
        match criticality {
            Criticality::Log => "Log",
            Criticality::Event => "Event",
            Criticality::Notify => "Notify",
            Criticality::Alert => "Alert",
        }
    }

    pub fn help(criticality: Criticality) -> &'static str {
        match criticality {
            Criticality::Log => "Saved in the log only. It never counts as unread.",
            Criticality::Event => "Saved and counted as unread, with no desktop notification.",
            Criticality::Notify => "Saved, counted as unread and shown as a desktop notification.",
            Criticality::Alert => {
                "Saved, counted as unread and sent to your notification channels."
            }
        }
    }
}

/// Readable name of a reachability event, used by alert rules and incident tables.
pub fn reachability_event_label(kind: ReachabilityEventKind) -> &'static str {
    match kind {
        ReachabilityEventKind::EndpointDown => "Target went down",
        ReachabilityEventKind::EndpointRecovered => "Target recovered",
        ReachabilityEventKind::HighLatency => "High latency",
        ReachabilityEventKind::PacketLoss => "Packet loss",
        ReachabilityEventKind::PathChanged => "Route changed",
        ReachabilityEventKind::HopFailure => "A hop on the route failed",
        ReachabilityEventKind::HopsSilentDestinationReachable => {
            "Route hops silent but target reachable"
        }
    }
}

/// Why an incident blames the hop it names.
pub fn cause_basis_text(basis: uplink_proto::reachability::CauseBasis) -> &'static str {
    use uplink_proto::reachability::CauseBasis;
    match basis {
        CauseBasis::NoHopAnswered => {
            "No hop answered in the failing checks, so the route is blamed from its first hop."
        }
        CauseBasis::LastAnsweringHop => {
            "The blamed hop is the first one after the last hop that still answered."
        }
        CauseBasis::LossOnset => {
            "Packet loss starts at the blamed hop and continues all the way to the target."
        }
        CauseBasis::DestinationOnlyLoss => {
            "Only the target itself lost packets, so the problem is most likely at the target."
        }
    }
}

/// Short name of the part a hop plays in an incident.
pub fn hop_role_label(role: uplink_proto::reachability::HopRole) -> &'static str {
    use uplink_proto::reachability::HopRole;
    match role {
        HopRole::Upstream => "Before the cause",
        HopRole::Cause => "Likely cause",
        HopRole::Downstream => "After the cause",
        HopRole::Destination => "Target",
    }
}

/// A reason an incident's blamed hop may be wrong or incomplete.
pub fn analysis_caveat_text(caveat: &uplink_proto::reachability::AnalysisCaveat) -> String {
    use uplink_proto::reachability::AnalysisCaveat;
    match caveat {
        AnalysisCaveat::RateLimitedHopsSkipped { ttls } => {
            let hops: Vec<String> = ttls.iter().map(u8::to_string).collect();
            format!(
                "Loss at hop {} was ignored because routers often rate limit the replies these checks rely on.",
                hops.join(", ")
            )
        }
        AnalysisCaveat::CauseDidNotReply => {
            "The blamed hop never replied, so its own numbers are unknown.".to_owned()
        }
        AnalysisCaveat::LossOnlyAtDestination => {
            "Loss was seen only at the target; hops on the route were clean.".to_owned()
        }
        AnalysisCaveat::NoTraceData => {
            "No route data was available when this incident fired.".to_owned()
        }
        AnalysisCaveat::SingleRunEvidence => "Only one failed check backs this verdict.".to_owned(),
        AnalysisCaveat::EnrichmentUnavailable => {
            "Host name and network details could not be looked up for the hops.".to_owned()
        }
    }
}

/// One line of reasoning about a hop, from measured data.
pub fn hop_finding_text(
    finding: &crate::features::reachability::model::hop_detail::Finding,
) -> String {
    use crate::features::reachability::model::hop_detail::Finding;
    match finding {
        Finding::NoData => "No checks have measured this hop yet.".to_owned(),
        Finding::IsCause => "This hop is the likely cause of the current incident.".to_owned(),
        Finding::NotCause => {
            "This hop is not the likely cause of the current incident.".to_owned()
        }
        Finding::NoActiveIncident => "The target has no incident right now.".to_owned(),
        Finding::SilentLaterHopsAnswer => {
            "This hop does not reply but later hops do, which is typical of a router that ignores trace probes, not of a fault."
                .to_owned()
        }
        Finding::SilentNothingAnswers => {
            "This hop does not reply and neither does anything after it.".to_owned()
        }
        Finding::LossNotAtTarget { here_pct, target_pct } => format!(
            "{here_pct:.0}% loss here but only {target_pct:.0}% at the target, probably the router rate limiting its replies, not real loss."
        ),
        Finding::LossReachesTarget { here_pct, target_pct } => format!(
            "{here_pct:.0}% loss here continues to the target ({target_pct:.0}%), so traffic is really being lost from this hop on."
        ),
        Finding::LossAtTarget { loss_pct } => {
            format!("This is the target and it lost {loss_pct:.0}% of its probes.")
        }
        Finding::RttJump { previous_ttl, delta_ms } => format!(
            "Round-trip time rises by {delta_ms:.0} ms compared with hop {previous_ttl}."
        ),
        Finding::RttAboveHealthy { now_ms, healthy_ms } => format!(
            "Round-trip time is {now_ms:.0} ms against {healthy_ms:.0} ms when this hop was healthy."
        ),
        Finding::SkippedAsRateLimited => {
            "The incident analysis skipped this hop as probable rate limiting.".to_owned()
        }
        Finding::Healthy => "No loss or delay is measured at this hop.".to_owned(),
    }
}

/// Readable name of an event kind, used by the log, filters and detail view.
pub fn event_kind_label(kind: &EventKind) -> String {
    match kind {
        EventKind::NetworkFirstSeen => "New app on the network".into(),
        EventKind::NetworkServiceFirstSeen => "New service on the network".into(),
        EventKind::NetworkThroughput => "High network throughput".into(),
        EventKind::InstallAdded => "Program installed".into(),
        EventKind::InstallUpdated => "Program updated".into(),
        EventKind::InstallRemoved => "Program removed".into(),
        EventKind::InstallFailed => "Install failed".into(),
        EventKind::AgentUpdateAvailable => "Arcane Uplink update available".into(),
        EventKind::AgentVersionChanged => "Arcane Uplink updated".into(),
        EventKind::SystemFileChanged => "System file changed".into(),
        EventKind::DeviceAdded => "Device connected".into(),
        EventKind::DeviceRemoved => "Device disconnected".into(),
        EventKind::HardwareChanged(class) => {
            format!("Hardware changed: {}", hardware_class_label(*class))
        }
        EventKind::ReachabilityIncident => "Target unreachable".into(),
        EventKind::AgentServiceChanged => "Arcane Uplink Service Change".into(),
        EventKind::EntityAction => "Arcane Uplink action".into(),
        EventKind::Other(id) => id.clone(),
    }
}

/// User-facing wording of an exclusion list for one kind of excluded entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExclusionCopy(pub ExclusionSubject);

impl ExclusionCopy {
    /// Plural of the subject noun; every noun in use is regular.
    pub fn plural(self) -> String {
        format!("{}s", self.0.noun())
    }

    /// "Excluded apps"
    pub fn title(self) -> String {
        format!("Excluded {}", self.plural())
    }

    /// "No apps are excluded"
    pub fn empty(self) -> String {
        format!("No {} are excluded", self.plural())
    }

    /// Explains the list for events of `kind`.
    pub fn description(self, kind: &EventKind) -> String {
        let plural = self.plural();
        let mut chars = plural.chars();
        let first = chars.next().map(|c| c.to_ascii_uppercase());
        format!(
            "{}{} listed here never raise {} events. Add one from an event's details, or remove \
             it here.",
            first.unwrap_or_default(),
            chars.as_str(),
            event_kind_label(kind)
        )
    }

    /// Whether the entity key is meaningful to a person and worth showing as a subtitle.
    pub fn shows_key(self) -> bool {
        self.0 == ExclusionSubject::App
    }
}

fn hardware_class_label(class: HardwareClass) -> &'static str {
    match class {
        HardwareClass::Gpu => "GPU",
        HardwareClass::Disk => "disk",
        HardwareClass::Nic => "network adapter",
        HardwareClass::Monitor => "monitor",
        HardwareClass::Ram => "memory",
    }
}

// region: restart service

pub const RESTART_SERVICE: &str = "Restart service";
pub const RESTART_HINT: &str = "Use this if monitoring looks stuck.";
pub const RESTART_CONFIRM_TITLE: &str = "Restart the service?";
pub const RESTART_CONFIRM_BODY: &str =
    "Monitoring pauses for a few seconds while the service restarts. Your history is kept.";
pub const RESTARTING: &str = "Restarting...";
pub const RESTART_DONE: &str = "The service restarted and is monitoring again.";
pub const RESTART_STARTED: &str = "Restarting the service";
pub const RESTART_SLOW: &str = "Taking longer than usual - still waiting for the service to start";
pub const RESTART_MONITORING_RESUMES: &str = "Monitoring resumes when the service is back.";
pub const RESTART_STAGE_STOPPING: &str = "Restarting the service - waiting for it to stop";
pub const RESTART_STAGE_WAITING: &str = "Restarting the service - waiting for it to start";
pub const RESTART_STAGE_RECONNECTING: &str = "Restarting the service - reconnecting";
pub const RESTART_STAGE_SLOW: &str = RESTART_SLOW;
pub const RESTART_TIMED_OUT: &str =
    "The service did not come back after restarting. If it starts later, the app reconnects on its own.";

/// A restart stage line with the seconds spent so far.
pub fn restart_progress(stage: &str, elapsed_secs: u64) -> String {
    format!("{stage} ({elapsed_secs} s)")
}
pub const RESTART_UNSUPPORTED: &str =
    "This version of the service cannot restart itself. Restart it from the system instead:";

/// User-facing text for a failed open, reveal or lookup action. The technical detail belongs in
/// the log, not the toast.
pub fn shell_action_failed(error: &uplink_host::shell_actions::ShellActionError) -> String {
    use uplink_host::shell_actions::ShellActionError;
    match error {
        ShellActionError::NotLocal => {
            "This location is not on this computer. Open it from the machine that owns it.".into()
        }
        ShellActionError::Missing => {
            "The file or folder no longer exists. Refresh the list and try again.".into()
        }
        ShellActionError::Launch(_) => {
            "Could not open it. Check that a default app is set for this type and try again.".into()
        }
        ShellActionError::Unsupported(reason) => (*reason).to_owned(),
        ShellActionError::InvalidUrl => {
            "The lookup address is not valid. Fix it in Settings and try again.".into()
        }
        ShellActionError::EmptyQuery => "There is nothing to look up. Select a value first.".into(),
    }
}

// endregion

#[cfg(test)]
mod tests {
    use super::*;

    const REACHABILITY_KINDS: [ReachabilityEventKind; 7] = [
        ReachabilityEventKind::EndpointDown,
        ReachabilityEventKind::EndpointRecovered,
        ReachabilityEventKind::HighLatency,
        ReachabilityEventKind::PacketLoss,
        ReachabilityEventKind::PathChanged,
        ReachabilityEventKind::HopFailure,
        ReachabilityEventKind::HopsSilentDestinationReachable,
    ];

    #[test]
    fn exclusion_copy_names_every_subject() {
        use ExclusionSubject::*;
        for (subject, plural) in [
            (App, "apps"),
            (Service, "services"),
            (Package, "packages"),
            (Device, "devices"),
            (Target, "targets"),
            (Component, "components"),
            (Path, "paths"),
            (Release, "releases"),
            (Action, "actions"),
            (Source, "sources"),
        ] {
            let copy = ExclusionCopy(subject);
            assert_eq!(copy.plural(), plural);
            assert_eq!(copy.title(), format!("Excluded {plural}"));
            assert_eq!(copy.empty(), format!("No {plural} are excluded"));
            let description = copy.description(&EventKind::InstallAdded);
            assert!(description.contains("Program installed"), "{description}");
            assert!(
                description.starts_with(&plural[..1].to_uppercase()),
                "{description}"
            );
        }
    }

    fn event_kinds() -> Vec<EventKind> {
        vec![
            EventKind::NetworkFirstSeen,
            EventKind::NetworkServiceFirstSeen,
            EventKind::NetworkThroughput,
            EventKind::InstallAdded,
            EventKind::InstallUpdated,
            EventKind::InstallRemoved,
            EventKind::InstallFailed,
            EventKind::AgentUpdateAvailable,
            EventKind::AgentVersionChanged,
            EventKind::SystemFileChanged,
            EventKind::DeviceAdded,
            EventKind::DeviceRemoved,
            EventKind::HardwareChanged(HardwareClass::Gpu),
            EventKind::ReachabilityIncident,
            EventKind::AgentServiceChanged,
            EventKind::EntityAction,
        ]
    }

    fn is_debug_name(label: &str) -> bool {
        !label.contains(' ') && label.chars().skip(1).any(|c| c.is_uppercase())
    }

    #[test]
    fn reachability_labels_are_not_debug_names() {
        for kind in REACHABILITY_KINDS {
            let label = reachability_event_label(kind);
            assert!(!is_debug_name(label), "{label}");
            assert_ne!(label, format!("{kind:?}"));
        }
    }

    #[test]
    fn event_kind_labels_are_not_debug_names_or_ids() {
        for kind in event_kinds() {
            let label = event_kind_label(&kind);
            assert!(!is_debug_name(&label), "{label}");
            assert!(!label.contains('_'), "{label}");
            assert!(!label.contains(&format!("{kind:?}")), "{label}");
        }
    }

    #[test]
    fn criticality_names_use_the_decided_levels() {
        let names: Vec<_> = CriticalityLabels::ALL
            .into_iter()
            .map(CriticalityLabels::name)
            .collect();
        assert_eq!(names, ["Log", "Event", "Notify", "Alert"]);
        for c in CriticalityLabels::ALL {
            assert!(!CriticalityLabels::help(c).is_empty());
        }
    }

    #[test]
    fn widget_mode_labels_are_phrases_not_ids() {
        let labels: Vec<_> = uplink_host::widgets::WidgetMode::ALL
            .into_iter()
            .map(widget_mode_label)
            .collect();
        assert_eq!(
            labels,
            ["Window", "Always on top", "On desktop", "Docked at top"]
        );
    }

    #[test]
    fn connection_messages_fit_every_cause() {
        for message in [
            NOT_CONNECTED,
            SERVICE_NEEDED_ACTION,
            crate::entity::messages::NOT_CONNECTED,
        ] {
            assert!(!message.contains("Start"), "{message}");
            assert!(!message.contains("not running"), "{message}");
        }
    }

    #[test]
    fn service_needed_names_the_feature() {
        assert_eq!(
            service_needed("Events"),
            "Events need the Arcane Uplink service"
        );
        assert_eq!(
            service_needed_singular("Software"),
            "Software needs the Arcane Uplink service"
        );
    }
}
