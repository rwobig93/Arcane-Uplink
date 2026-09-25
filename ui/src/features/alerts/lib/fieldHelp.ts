/**
 * Field help copy for the rule editor's "i" affordances (17-6). Every
 * sentence is drawn from confirmed agent behaviour, re-read directly from
 * `crates/uplink-proto/src/alerts.rs`,
 * `crates/uplink-agent/src/alerts/engine.rs` and
 * `crates/uplink-agent/src/alerts/lifecycle.rs` - not invented copy. See
 * those files' doc comments for the underlying proof.
 */
export const RULE_FIELD_HELP = {
  name: "Shown in the rules list, alert history and notifications.",
  enabled: "Disabled rules are kept but never evaluated - no alerts fire until re-enabled.",
  severity:
    "Recorded on the alert and the notification payload. It does not gate whether or when the rule fires.",
  cooldown:
    "Minimum time between re-fires of this rule, measured from the previous fire (not the previous resolve). 0 allows an immediate re-fire.",
  ruleKind:
    "What this rule evaluates: a metric threshold, a reachability event, network activity, or an install change.",
  actions:
    "Each selected channel gets one notification when this rule fires or resolves. Only notification actions are implemented today.",
  series:
    'The exact, case-sensitive series name this rule watches, e.g. "resources.cpu.total_pct" or "resources.disk.read_bps[sda]". A mistyped name will never match and never fire.',
  comparison:
    "Above fires when the value is strictly greater than the threshold; Below fires when it is strictly less.",
  threshold: "The value the sampled metric is compared against, using Comparison.",
  hysteresis:
    "Once firing, the rule only resolves after the value recovers past the threshold by this margin - it stops fire/resolve flapping around the threshold.",
  forSeconds:
    "The value must stay past the threshold continuously for this many seconds before the rule fires. Any sample that stops breaching resets the timer.",
} as const;
