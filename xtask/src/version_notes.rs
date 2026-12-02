//! `cargo xtask version notes [--version V]` - release notes for a version.
//!
//! A curated `CHANGELOG.md` section wins when present; otherwise the notes
//! are generated from the Conventional Commits since the latest `v*` tag.
//! [`ReleaseNotes`] is pure text/data (fixture-tested); `run` does the I/O.

use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};

use super::{GitHistory, ParsedCommit, Version, VersionPlanner, WorkspaceFiles};

pub struct ReleaseNotes;

impl ReleaseNotes {
    /// The body of the `## [<version>]` section (heading excluded, surrounding
    /// blank lines trimmed), or `None` when the changelog has no such section
    /// or the section is empty.
    pub fn changelog_section(changelog: &str, version: &str) -> Option<String> {
        let mut body: Vec<&str> = Vec::new();
        let mut in_section = false;
        for line in changelog.lines() {
            if let Some(heading) = line.strip_prefix("## ") {
                if in_section {
                    break;
                }
                in_section = Self::heading_version(heading) == Some(version);
                continue;
            }
            if in_section {
                body.push(line);
            }
        }
        if !in_section {
            return None;
        }
        let text = body.join("\n").trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    /// `[0.1.0] - unreleased` -> `0.1.0`.
    fn heading_version(heading: &str) -> Option<&str> {
        let rest = heading.trim().strip_prefix('[')?;
        let end = rest.find(']')?;
        Some(&rest[..end])
    }

    /// Markdown notes grouped by commit type: breaking changes first, then
    /// feat (Added), fix (Fixed), perf/refactor (Changed). Commits of any
    /// other type or that do not conform are omitted. `None` when nothing
    /// qualifies.
    pub fn from_commits(commits: &[(String, String)]) -> Option<String> {
        let mut breaking = Vec::new();
        let mut added = Vec::new();
        let mut fixed = Vec::new();
        let mut changed = Vec::new();
        for (subject, body) in commits {
            let parsed = VersionPlanner::parse_commit(subject, body);
            if !parsed.conforms {
                continue;
            }
            let entry = Self::entry(subject, &parsed);
            if parsed.breaking {
                breaking.push(entry);
                continue;
            }
            match parsed.commit_type.as_str() {
                "feat" => added.push(entry),
                "fix" => fixed.push(entry),
                "perf" | "refactor" => changed.push(entry),
                _ => {}
            }
        }

        let mut out = String::new();
        for (title, entries) in [
            ("Breaking changes", &breaking),
            ("Added", &added),
            ("Fixed", &fixed),
            ("Changed", &changed),
        ] {
            if entries.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("### {title}\n\n"));
            for entry in entries {
                out.push_str(&format!("- {entry}\n"));
            }
        }
        (!out.is_empty()).then(|| out.trim_end().to_string())
    }

    fn entry(subject: &str, parsed: &ParsedCommit) -> String {
        let description = subject
            .split_once(": ")
            .map_or(subject, |(_, description)| description)
            .trim();
        match &parsed.scope {
            Some(scope) => format!("{scope}: {description}"),
            None => description.to_string(),
        }
    }
}

/// `args` is everything after `notes`: `[--version V]`. Prints the notes to
/// stdout; fails when neither the changelog nor the commit history yields any.
pub(super) fn run(
    workspace: &WorkspaceFiles<'_>,
    git: &GitHistory<'_>,
    args: &[String],
) -> Result<i32> {
    let mut version: Option<String> = None;
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--version" => {
                let value = iter
                    .next()
                    .context("version notes: --version needs a value")?;
                version = Some(Version::parse(value)?.to_string());
            }
            other => bail!("version notes: unknown argument '{other}'"),
        }
    }
    let version = match version {
        Some(version) => version,
        None => workspace.declared_version()?.to_string(),
    };

    let changelog = read_changelog(workspace.repo_root);
    if let Some(section) = changelog
        .as_deref()
        .and_then(|text| ReleaseNotes::changelog_section(text, &version))
    {
        println!("{section}");
        return Ok(0);
    }

    let range = match git.latest_tag()? {
        Some(tag) => format!("{tag}..HEAD"),
        None => "HEAD".to_string(),
    };
    let commits: Vec<(String, String)> = git
        .commits(&range)?
        .into_iter()
        .map(|(_, subject, body)| (subject, body))
        .collect();
    match ReleaseNotes::from_commits(&commits) {
        Some(notes) => {
            println!("{notes}");
            Ok(0)
        }
        None => bail!(
            "version notes: no CHANGELOG.md section for {version} and no release-worthy \
             Conventional Commits in '{range}'"
        ),
    }
}

fn read_changelog(repo_root: &Path) -> Option<String> {
    fs::read_to_string(repo_root.join("CHANGELOG.md")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGELOG: &str = "# Changelog\n\nIntro.\n\n## [0.2.0] - 2027-01-02\n\n### Added\n\n- thing\n\n## [0.1.0] - unreleased\n\n### Highlights\n\n- first\n\n### Added\n\n- other\n\n## [0.0.1] - 2026-01-01\n\n- old\n";

    fn commit(subject: &str, body: &str) -> (String, String) {
        (subject.to_string(), body.to_string())
    }

    #[test]
    fn section_returns_only_the_requested_version() {
        let section = ReleaseNotes::changelog_section(CHANGELOG, "0.1.0").unwrap();
        assert!(section.starts_with("### Highlights"));
        assert!(section.ends_with("- other"));
        assert!(!section.contains("thing"));
        assert!(!section.contains("old"));
    }

    #[test]
    fn section_handles_first_and_last_sections() {
        let first = ReleaseNotes::changelog_section(CHANGELOG, "0.2.0").unwrap();
        assert_eq!(first, "### Added\n\n- thing");
        let last = ReleaseNotes::changelog_section(CHANGELOG, "0.0.1").unwrap();
        assert_eq!(last, "- old");
    }

    #[test]
    fn section_missing_or_empty_is_none() {
        assert_eq!(ReleaseNotes::changelog_section(CHANGELOG, "9.9.9"), None);
        let empty = "## [1.0.0] - x\n\n## [0.9.0] - y\n\n- a\n";
        assert_eq!(ReleaseNotes::changelog_section(empty, "1.0.0"), None);
    }

    #[test]
    fn commits_group_by_type_with_breaking_first() {
        let commits = vec![
            commit("fix(net): handle timeout", ""),
            commit("feat(ui): add widget", ""),
            commit("docs: tweak readme", ""),
            commit("perf: faster diff", ""),
            commit("refactor!: drop old api", ""),
            commit("not conventional", ""),
            commit("chore: bump", "BREAKING CHANGE: gone"),
        ];
        let notes = ReleaseNotes::from_commits(&commits).unwrap();
        assert_eq!(
            notes,
            "### Breaking changes\n\n- drop old api\n- bump\n\n### Added\n\n- ui: add widget\n\n### Fixed\n\n- net: handle timeout\n\n### Changed\n\n- faster diff"
        );
    }

    #[test]
    fn commits_without_release_worthy_entries_yield_none() {
        let commits = vec![commit("docs: a", ""), commit("ci: b", "")];
        assert_eq!(ReleaseNotes::from_commits(&commits), None);
    }
}
