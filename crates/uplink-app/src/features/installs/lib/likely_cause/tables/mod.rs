//! Reviewable lookup tables. Every table is sorted by `code` so lookups can binary search; the
//! tests guard order, uniqueness and non-empty text.

pub mod bugchecks;
pub mod exceptions;
pub mod hresults;
pub mod signals;

/// One known code with its plain explanation and first troubleshooting steps.
#[derive(Debug, PartialEq, Eq)]
pub struct CodeEntry {
    pub code: u32,
    /// The symbolic name (`STATUS_ACCESS_VIOLATION`, `SIGSEGV`) when the code has one.
    pub name: Option<&'static str>,
    pub headline: &'static str,
    pub explanation: &'static str,
    pub steps: &'static [&'static str],
}

/// Finds `code` in a table sorted by code.
pub fn find(table: &'static [CodeEntry], code: u32) -> Option<&'static CodeEntry> {
    table
        .binary_search_by_key(&code, |entry| entry.code)
        .ok()
        .map(|i| &table[i])
}

#[cfg(test)]
pub(crate) fn assert_table_is_sound(name: &str, table: &[CodeEntry]) {
    assert!(!table.is_empty(), "{name} is empty");
    for pair in table.windows(2) {
        assert!(
            pair[0].code < pair[1].code,
            "{name}: {:#x} is not sorted before {:#x}",
            pair[0].code,
            pair[1].code
        );
    }
    for entry in table {
        assert!(!entry.headline.is_empty(), "{name}: {:#x}", entry.code);
        assert!(!entry.explanation.is_empty(), "{name}: {:#x}", entry.code);
        assert!(!entry.steps.is_empty(), "{name}: {:#x}", entry.code);
        assert!(entry.steps.iter().all(|s| !s.is_empty()));
        assert!(!entry.headline.contains('\u{2014}'));
        assert!(!entry.explanation.contains('\u{2014}'));
        assert!(entry.name.is_none_or(|n| !n.is_empty()));
    }
}
