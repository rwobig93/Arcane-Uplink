//! Help copy for the rule editor's "i" affordances. Each sentence describes confirmed agent
//! behaviour (`uplink-proto` alerts types, the agent's alert engine and lifecycle).

pub const NAME: &str = "Shown in the rules list, alert history and notifications.";
pub const ENABLED: &str =
    "Disabled rules are kept but never evaluated - no alerts fire until re-enabled.";
pub const SEVERITY: &str = "Recorded on the alert and the notification payload. It does not gate whether or when the rule fires.";
pub const COOLDOWN: &str = "Minimum time between re-fires of this rule, measured from the previous fire (not the previous resolve). 0 allows an immediate re-fire.";
pub const RULE_KIND: &str = "What this rule evaluates: a metric threshold, a reachability event, network activity, or an install change.";
pub const ACTIONS: &str = "Each selected channel gets one notification when this rule fires or resolves. Only notification actions are implemented today.";
pub const SERIES: &str = "The exact, case-sensitive series name this rule watches, e.g. \"resources.cpu.total_pct\" or \"resources.disk.read_bps[sda]\". A mistyped name will never match and never fire.";
pub const COMPARISON: &str = "Above fires when the value is strictly greater than the threshold; Below fires when it is strictly less.";
pub const THRESHOLD: &str = "The value the sampled metric is compared against, using Comparison.";
pub const HYSTERESIS: &str = "Once firing, the rule only resolves after the value recovers past the threshold by this margin - it stops fire/resolve flapping around the threshold.";
pub const FOR_SECONDS: &str = "The value must stay past the threshold continuously for this many seconds before the rule fires. Any sample that stops breaching resets the timer.";
