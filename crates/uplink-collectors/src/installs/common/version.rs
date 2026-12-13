//! Package version ordering shared by the diff engine and the sources.
//!
//! Not a full implementation of any one scheme (dpkg, rpm, semver): versions
//! are split into numeric and alphabetic runs, numeric runs compare by value
//! and alphabetic runs case-insensitively. That is enough to order the
//! versions one product reports over time (`1.9 < 1.10`, `2:8.2-1 < 2:8.3-1`)
//! and to make merges independent of listing order.

use std::cmp::Ordering;

/// Orders two version strings. Separators (`.`, `-`, `+`, `:`, `_`, `~`,
/// spaces) only split runs; numeric runs ignore leading zeros, so `2024.1`
/// and `2024.01` are equal. When one version is a prefix of the other, the
/// longer one is greater. Equal runs throughout fall back to a plain string
/// compare only when the inputs have no runs at all.
pub fn compare(a: &str, b: &str) -> Ordering {
    let left: Vec<Run<'_>> = runs(a).collect();
    let right: Vec<Run<'_>> = runs(b).collect();
    if left.is_empty() && right.is_empty() {
        return a.cmp(b);
    }
    for (l, r) in left.iter().zip(&right) {
        let order = l.cmp_run(r);
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

/// [`compare`] for optional versions: a missing version sorts lowest.
pub fn compare_opt(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => compare(a, b),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

#[derive(Debug, Clone, Copy)]
enum Run<'a> {
    Number(&'a str),
    Word(&'a str),
}

impl Run<'_> {
    fn cmp_run(&self, other: &Run<'_>) -> Ordering {
        match (self, other) {
            (Run::Number(a), Run::Number(b)) => cmp_digits(a, b),
            (Run::Word(a), Run::Word(b)) => a
                .chars()
                .map(|c| c.to_ascii_lowercase())
                .cmp(b.chars().map(|c| c.to_ascii_lowercase())),
            // `1.0.1` is newer than `1.0.rc1`.
            (Run::Number(_), Run::Word(_)) => Ordering::Greater,
            (Run::Word(_), Run::Number(_)) => Ordering::Less,
        }
    }
}

/// Numeric compare of two ASCII digit runs of any length.
fn cmp_digits(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn runs(version: &str) -> impl Iterator<Item = Run<'_>> {
    let mut rest = version;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let first = rest.chars().next()?;
        let numeric = first.is_ascii_digit();
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() || c.is_ascii_digit() != numeric)
            .unwrap_or(rest.len());
        let (run, tail) = rest.split_at(end);
        rest = tail;
        Some(if numeric {
            Run::Number(run)
        } else {
            Run::Word(run)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_runs_compare_by_value() {
        assert_eq!(compare("1.9", "1.10"), Ordering::Less);
        assert_eq!(compare("1.10", "1.9"), Ordering::Greater);
        assert_eq!(compare("24.08", "23.01"), Ordering::Greater);
        assert_eq!(
            compare("123456789012345678901234567890", "99"),
            Ordering::Greater
        );
    }

    #[test]
    fn leading_zeros_do_not_matter() {
        assert_eq!(compare("2024.1", "2024.01"), Ordering::Equal);
        assert_eq!(compare("2024.01", "2024.1"), Ordering::Equal);
    }

    #[test]
    fn longer_versions_are_newer_than_their_prefix() {
        assert_eq!(compare("1.0", "1.0.1"), Ordering::Less);
        assert_eq!(compare("6.8.0-50", "6.8.0"), Ordering::Greater);
    }

    #[test]
    fn non_numeric_tails_order_after_numbers_and_alphabetically() {
        assert_eq!(compare("1.0.rc1", "1.0.1"), Ordering::Less);
        assert_eq!(compare("1.0beta", "1.0alpha"), Ordering::Greater);
        assert_eq!(compare("1.0-BETA", "1.0-beta"), Ordering::Equal);
        assert_eq!(
            compare("2:8.2.3995-1ubuntu2.15", "2:8.2.3995-1ubuntu2.9"),
            Ordering::Greater
        );
        assert_eq!(compare("1:1.0", "2.0"), Ordering::Less);
    }

    #[test]
    fn versions_without_runs_fall_back_to_string_order() {
        assert_eq!(compare("", ""), Ordering::Equal);
        assert_eq!(compare("-", "+"), "-".cmp("+"));
        assert_eq!(compare("", "1"), Ordering::Less);
    }

    #[test]
    fn missing_versions_sort_lowest() {
        assert_eq!(compare_opt(None, Some("0")), Ordering::Less);
        assert_eq!(compare_opt(Some("0"), None), Ordering::Greater);
        assert_eq!(compare_opt(None, None), Ordering::Equal);
        assert_eq!(compare_opt(Some("2"), Some("10")), Ordering::Less);
    }
}
