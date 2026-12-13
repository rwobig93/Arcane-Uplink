//! The rule type: a static, data-driven description of when a rule applies and what it says.

use uplink_proto::installs::ReliabilityKind;

use super::facts::{Facts, Os};
use super::model::Confidence;
use super::tables::CodeEntry;

/// Rules fire per layer. When several layers match, the most specific one supplies the headline
/// and the others add their steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// What the record kind alone implies, plus kind specific facts.
    Kind,
    /// A known exception, bug check, error, signal or exit status.
    Code,
    /// The faulting module.
    Module,
    /// A combination of facts that identifies a situation.
    Context,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsScope {
    Any,
    Windows,
    Linux,
}

impl OsScope {
    fn allows(self, os: Os) -> bool {
        matches!(
            (self, os),
            (Self::Any, _) | (Self::Windows, Os::Windows) | (Self::Linux, Os::Linux)
        )
    }
}

/// One test against the record. All conditions of a rule must hold.
#[derive(Clone, Copy)]
pub enum Condition {
    DetailEquals(&'static str, &'static str),
    DetailEqualsAny(&'static str, &'static [&'static str]),
    DetailPrefix(&'static str, &'static str),
    DetailPresent(&'static str),
    ProviderIs(&'static str),
    MessageContains(&'static str),
    ModuleIn(&'static [&'static str]),
    /// A test the declarative forms cannot express.
    Check(fn(&Facts) -> bool),
}

impl Condition {
    fn holds(&self, facts: &Facts) -> bool {
        match *self {
            Self::DetailEquals(key, value) => facts
                .detail(key)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case(value)),
            Self::DetailEqualsAny(key, values) => facts
                .detail(key)
                .is_some_and(|v| values.iter().any(|x| v.trim().eq_ignore_ascii_case(x))),
            Self::DetailPrefix(key, prefix) => facts.detail(key).is_some_and(|v| {
                v.trim()
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            }),
            Self::DetailPresent(key) => facts.detail(key).is_some_and(|v| !v.trim().is_empty()),
            Self::ProviderIs(provider) => facts.event.provider.eq_ignore_ascii_case(provider),
            Self::MessageContains(needle) => facts.event.message.as_deref().is_some_and(|m| {
                m.to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase())
            }),
            Self::ModuleIn(modules) => facts
                .module
                .as_deref()
                .is_some_and(|m| modules.contains(&m)),
            Self::Check(test) => test(facts),
        }
    }
}

/// What a rule says when it fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Produced {
    pub headline: String,
    pub explanation: String,
    pub steps: Vec<String>,
    pub confidence: Confidence,
}

impl Produced {
    pub fn from_entry(entry: &CodeEntry, confidence: Confidence) -> Self {
        Self {
            headline: entry.headline.to_owned(),
            explanation: entry.explanation.to_owned(),
            steps: entry.steps.iter().map(|s| (*s).to_owned()).collect(),
            confidence,
        }
    }

    pub fn new(
        headline: impl Into<String>,
        explanation: impl Into<String>,
        steps: &[&str],
        confidence: Confidence,
    ) -> Self {
        Self {
            headline: headline.into(),
            explanation: explanation.into(),
            steps: steps.iter().map(|s| (*s).to_owned()).collect(),
            confidence,
        }
    }
}

pub struct Rule {
    pub id: &'static str,
    pub layer: Layer,
    pub kinds: &'static [ReliabilityKind],
    pub os: OsScope,
    pub when: &'static [Condition],
    /// `None` when the facts turn out not to fit after all (for example a code missing from
    /// its table), so a rule never states something it cannot back.
    pub produce: fn(&Facts) -> Option<Produced>,
}

impl Rule {
    /// The rule's output when it applies to `facts`.
    pub fn apply(&self, facts: &Facts) -> Option<Produced> {
        let applies = self.kinds.contains(&facts.kind())
            && self.os.allows(facts.os)
            && self.when.iter().all(|c| c.holds(facts));
        applies.then(|| (self.produce)(facts)).flatten()
    }
}

/// A rule that fired with its output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub id: &'static str,
    pub layer: Layer,
    pub produced: Produced,
}

/// The first matching rule of each layer, most specific layer first. Rule order inside `rules`
/// is the priority inside a layer.
pub fn matches(rules: &[Rule], facts: &Facts) -> Vec<Match> {
    let mut found: Vec<Match> = Vec::new();
    for rule in rules {
        if found.iter().any(|m| m.layer == rule.layer) {
            continue;
        }
        if let Some(produced) = rule.apply(facts) {
            found.push(Match {
                id: rule.id,
                layer: rule.layer,
                produced,
            });
        }
    }
    found.sort_by_key(|m| std::cmp::Reverse(m.layer));
    found
}

/// Folds the matches into one result: the most specific match leads, every match contributes
/// its steps once.
pub fn compose(found: Vec<Match>) -> Option<(&'static str, Produced)> {
    let mut found = found.into_iter();
    let lead = found.next()?;
    let mut produced = lead.produced;
    for other in found {
        for step in other.produced.steps {
            if !produced.steps.contains(&step) {
                produced.steps.push(step);
            }
        }
    }
    Some((lead.id, produced))
}
