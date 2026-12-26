//! [`ExclusionMatcher`]: the compiled form of [`EventSettings::exclusions`],
//! shared by the agent (which drops excluded drafts) and the app (which
//! previews patterns and shows whether an event is already excluded).

use std::collections::{BTreeMap, HashSet};

use regex_automata::{meta, nfa::thompson::WhichCaptures};

use super::{EventKind, EventSettings, ExclusionKey, ExclusionProblem};

/// Longest [`super::EntityExclusion::pattern`] in bytes.
pub const MAX_EXCLUSION_PATTERN_BYTES: usize = 512;

/// Cap on the compiled size of one exclusion pattern, in bytes. Any local
/// user may store exclusions, so this bounds what one entry can make the
/// agent allocate. Generated path patterns compile to a few KiB to about
/// 20 KiB; one Unicode `\w+` takes about 50 KiB, `\w{50}` about 2.5 MiB.
pub const EXCLUSION_PATTERN_SIZE_LIMIT: usize = 128 * 1024;

/// Upper bound on entries across all kinds. The number of kinds is open
/// ([`EventKind::Other`]), so the per-kind limit alone bounds nothing.
pub const MAX_TOTAL_EXCLUSIONS: usize = 1024;

/// Cap on the memory all compiled patterns may hold together, search caches
/// included, as estimated by [`CompiledPattern::cost`]. Room for several
/// hundred generated path patterns.
pub const MAX_EXCLUSION_COMPILED_BYTES: usize = 64 * 1024 * 1024;

/// Capacity of each of a pattern's two lazy DFA caches (forward and reverse).
const PATTERN_CACHE_CAPACITY: usize = 32 * 1024;

/// What a pattern's search state may hold besides what scales with its
/// compiled size: both lazy DFA caches and their fixed bookkeeping.
const PATTERN_SEARCH_OVERHEAD: usize = 2 * PATTERN_CACHE_CAPACITY + 8 * 1024;

/// One usable exclusion pattern.
#[derive(Debug)]
pub struct CompiledPattern(meta::Regex);

impl CompiledPattern {
    pub fn is_match(&self, subject: &str) -> bool {
        self.0.is_match(subject)
    }

    /// Upper estimate of the bytes this pattern holds once it has searched:
    /// the compiled program, as much again for the search state that grows
    /// with it, and the fixed search caches.
    pub fn cost(&self) -> usize {
        2 * self.0.memory_usage() + PATTERN_SEARCH_OVERHEAD
    }
}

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
    patterns: Vec<CompiledPattern>,
}

/// An exclusion left out of an [`ExclusionMatcher`] because its pattern
/// cannot be used or it is past the total limits. Names the entry by position, never by pattern text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedExclusion {
    pub kind: EventKind,
    pub index: usize,
    pub problem: ExclusionProblem,
}

impl ExclusionMatcher {
    /// Compiles every kind's exclusions. An entry without a pattern matches
    /// its key exactly; an entry whose pattern is unusable is skipped and
    /// returned, so stored settings always load. Entries past
    /// [`MAX_TOTAL_EXCLUSIONS`], and every pattern from the one that would
    /// pass [`MAX_EXCLUSION_COMPILED_BYTES`], are skipped the same way.
    /// Known kinds come first in the map, so unknown ones are cut first.
    pub fn compile(settings: &EventSettings) -> (Self, Vec<SkippedExclusion>) {
        let mut matcher = Self::default();
        let mut skipped = Vec::new();
        let mut entries = 0;
        let mut bytes = 0;
        let mut over_budget = false;
        for (kind, list) in &settings.exclusions {
            let mut compiled = KindMatcher::default();
            for (index, entry) in list.iter().enumerate() {
                let mut skip = |problem| {
                    skipped.push(SkippedExclusion {
                        kind: kind.clone(),
                        index,
                        problem,
                    });
                };
                entries += 1;
                if entries > MAX_TOTAL_EXCLUSIONS {
                    skip(ExclusionProblem::OverBudget);
                    continue;
                }
                let Some(pattern) = &entry.pattern else {
                    compiled.keys.insert(entry.key.clone());
                    continue;
                };
                if over_budget {
                    skip(ExclusionProblem::OverBudget);
                    continue;
                }
                match Self::compile_pattern(pattern) {
                    Ok(regex) if bytes + regex.cost() <= MAX_EXCLUSION_COMPILED_BYTES => {
                        bytes += regex.cost();
                        compiled.patterns.push(regex);
                    }
                    Ok(_) => {
                        over_budget = true;
                        skip(ExclusionProblem::OverBudget);
                    }
                    Err(problem) => skip(problem),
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
    pub fn compile_pattern(pattern: &str) -> Result<CompiledPattern, ExclusionProblem> {
        if pattern.is_empty() {
            return Err(ExclusionProblem::PatternEmpty);
        }
        if pattern.len() > MAX_EXCLUSION_PATTERN_BYTES {
            return Err(ExclusionProblem::PatternTooLong);
        }
        // Only `is_match` is used, so no captures; the engines left out
        // allocate up to 1 MiB per pattern outside the size limit.
        let config = meta::Config::new()
            .nfa_size_limit(Some(EXCLUSION_PATTERN_SIZE_LIMIT))
            .which_captures(WhichCaptures::None)
            .onepass(false)
            .dfa(false)
            .backtrack(false)
            .hybrid_cache_capacity(PATTERN_CACHE_CAPACITY);
        meta::Builder::new()
            .configure(config)
            .build(pattern)
            .map(CompiledPattern)
            .map_err(|err| match err.size_limit() {
                Some(_) => ExclusionProblem::PatternTooComplex,
                None => ExclusionProblem::PatternInvalid,
            })
    }
}
