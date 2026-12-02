//! Help copy for the rule editor's "i" affordances. Each sentence describes confirmed service
//! behavior (`uplink-proto` alerts types, the alert engine and lifecycle).

pub const NAME: &str = "Shown in the rules list, alert history and notifications.";
pub const ENABLED: &str =
    "A rule that is off is kept but never checked, so it raises no alerts until you turn it on.";
pub const SEVERITY: &str = "Shown on the alert and in notifications so you can tell important alerts apart. It does not change when the rule alerts.";
pub const COOLDOWN: &str = "After this rule alerts, it waits at least this long before it can alert again. 0 means no wait.";
pub const RULE_KIND: &str = "What this rule watches: a resource limit, a problem with a monitored target, an app's network activity, or a change to installed programs.";
pub const ACTIONS: &str =
    "Each channel you pick gets a notification when this alert starts and when it clears.";
pub const SERIES: &str = "Choose a reading such as CPU total or Disk read. Type a custom name only if you know the exact reading name.";
pub const COMPARISON: &str = "Above alerts when the value is greater than the limit. Below alerts when it is less than the limit.";
pub const THRESHOLD: &str = "The value the reading is compared against.";
pub const HYSTERESIS: &str = "The value must move this far back inside the limit before the alert clears. Stops rapid on and off alerts.";
pub const FOR_SECONDS: &str = "The value must stay past the limit for this many seconds before the rule alerts. If it drops back inside the limit, the count starts over.";
