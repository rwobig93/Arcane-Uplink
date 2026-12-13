//! Turns a reliability record into a probable cause, ordered troubleshooting steps and web
//! search terms. Pure logic over data tables so it behaves identically on every platform; the
//! Windows and Linux rules are chosen by the detail keys a record carries.

pub mod facts;
pub mod model;
pub mod rule;
pub mod rules;
pub mod search;
pub mod tables;

use uplink_proto::installs::ReliabilityEvent;

pub use model::{Confidence, LikelyCause, SearchPlan, SearchTerm};

impl LikelyCause {
    /// The most specific cause the rules can back, or `None` when only the generic hint of the
    /// record kind applies.
    pub fn for_event(event: &ReliabilityEvent) -> Option<Self> {
        let facts = facts::Facts::from_event(event);
        let found = rule::matches(rules::RULES, &facts);
        let (id, produced) = rule::compose(found)?;
        Some(Self {
            id,
            headline: produced.headline,
            explanation: produced.explanation,
            steps: produced.steps,
            confidence: produced.confidence,
            search: SearchPlan::for_event(&facts),
        })
    }
}

#[cfg(test)]
mod tests;
