//! [`ExclusionMatcher`]: the compiled form of [`EventSettings::exclusions`],
//! shared by the agent (which drops excluded drafts) and the app (which
//! previews patterns and shows whether an event is already excluded).

use std::collections::{BTreeMap, HashSet};

use regex::{Regex, RegexBuilder};

use super::{EventKind, EventSettings, ExclusionKey, ExclusionProblem};

/// Longest [`super::EntityExclusion::pattern`] in bytes.
pub const MAX_EXCLUSION_PATTERN_BYTES: usize = 512;

/// Cap on the compiled size of one exclusion pattern, in bytes. Any local
/// user may store exclusions, so this bounds what one entry can make the
/// agent allocate. Generated path patterns compile to a few KiB to about
/// 20 KiB; one Unicode `\w+` takes about 50 KiB, `\w{50}` about 2.5 MiB.
pub const EXCLUSION_PATTERN_SIZE_LIMIT: usize = 128 * 1024;

/// The exclusions of every kind, compiled once per settings change so
/// matching an event never compiles.
#[derive(Debug, Default)]
pub struct ExclusionMatcher {
    kinds: BTreeMap<EventKind, KindMatcher>,
}

#[derive(Debug, Default)]
struct KindMatcher {
    /// Keys of entries without a pattern, matched exactly against
    /// [`ExclusionKey::key`].
    keys: HashSet<String>,
    /// Patterns matched against [`ExclusionKey::subject`].
    patterns: Vec<Regex>,
}

/// An exclusion left out of an [`ExclusionMatcher`] because its pattern
/// cannot be used. Names the entry by position, never by pattern text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedExclusion {
    pub kind: EventKind,
    pub index: usize,
    pub problem: ExclusionProblem,
}

impl ExclusionMatcher {
    /// Compiles every kind's exclusions. An entry without a pattern matches
    /// its key exactly; an entry whose pattern is unusable is skipped and
    /// returned, so stored settings always load.
    pub fn compile(settings: &EventSettings) -> (Self, Vec<SkippedExclusion>) {
        let mut matcher = Self::default();
        let mut skipped = Vec::new();
        for (kind, list) in &settings.exclusions {
            let mut compiled = KindMatcher::default();
            for (index, entry) in list.iter().enumerate() {
                let Some(pattern) = &entry.pattern else {
                    compiled.keys.insert(entry.key.clone());
                    continue;
                };
                match Self::compile_pattern(pattern) {
                    Ok(regex) => compiled.patterns.push(regex),
                    Err(problem) => skipped.push(SkippedExclusion {
                        kind: kind.clone(),
                        index,
                        problem,
                    }),
                }
            }
            if !compiled.keys.is_empty() || !compiled.patterns.is_empty() {
                matcher.kinds.insert(kind.clone(), compiled);
            }
        }
        (matcher, skipped)
    }

    /// Whether events of `kind` about `entity` are excluded: an entry without
    /// a pattern names its key, or a pattern matches its subject.
    pub fn excludes(&self, kind: &EventKind, entity: &ExclusionKey) -> bool {
        let Some(compiled) = self.kinds.get(kind) else {
            return false;
        };
        compiled.keys.contains(&entity.key)
            || entity.subject.as_deref().is_some_and(|subject| {
                compiled
                    .patterns
                    .iter()
                    .any(|regex| regex.is_match(subject))
            })
    }

    /// Whether no kind has a usable exclusion.
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// `pattern` compiled with the limits stored settings are held to, or why
    /// it may not be stored.
    pub fn compile_pattern(pattern: &str) -> Result<Regex, ExclusionProblem> {
        if pattern.is_empty() {
            return Err(ExclusionProblem::PatternEmpty);
        }
        if pattern.len() > MAX_EXCLUSION_PATTERN_BYTES {
            return Err(ExclusionProblem::PatternTooLong);
        }
        RegexBuilder::new(pattern)
            .size_limit(EXCLUSION_PATTERN_SIZE_LIMIT)
            .build()
            .map_err(|err| match err {
                regex::Error::CompiledTooBig(_) => ExclusionProblem::PatternTooComplex,
                _ => ExclusionProblem::PatternInvalid,
            })
    }
}
