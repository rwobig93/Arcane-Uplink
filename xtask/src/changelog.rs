//! Changelog and release notes rendered by git-cliff from Conventional
//! Commits, with the grouping in the repository's `cliff.toml`.
//!
//! - `cargo xtask changelog [--version X.Y.Z] [--output <file>]` writes the
//!   whole history to `CHANGELOG.md` (not committed). Commits after the
//!   latest release tag form `[Unreleased]`, or `[X.Y.Z]` with `--version`.
//! - `cargo xtask version notes` (`version_notes.rs`) renders one release's
//!   section through [`NotesRange`], [`ReleaseSection`] and [`UpdateSummary`].
//!
//! Group headings are `###` under each release in the changelog and `##` in
//! one release's notes.
//!
//! git-cliff gets commit SHAs, never tag names: `<previous tag sha>..<end sha>`,
//! or the lone `<end sha>` (history up to that commit) for the first release.
//! Range selection reads git through the [`Revisions`] seam so it is tested
//! with a fake; [`GitCliff`] is the only part that runs git-cliff.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

/// The git-cliff release the CI image pins (`docker/ui-build/Dockerfile`).
pub const GIT_CLIFF_VERSION: &str = "2.14.2";

/// Base of the commit links `cliff.toml` writes.
const COMMIT_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/-/commit/");

/// Release tags `git describe` may pick as the previous release.
const RELEASE_TAG_GLOB: &str = "v[0-9]*";

/// Read-only revision lookups range selection needs.
pub trait Revisions {
    /// The full commit SHA `rev` resolves to, or `None` when it does not exist.
    fn commit(&self, rev: &str) -> Result<Option<String>>;
    /// The nearest release tag reachable from `rev` (`rev` itself included),
    /// or `None` when there is none.
    fn nearest_release_tag(&self, rev: &str) -> Result<Option<String>>;
}

/// [`Revisions`] backed by the `git` CLI in a repository.
pub struct GitRevisions<'a> {
    pub repo_root: &'a Path,
}

impl GitRevisions<'_> {
    /// Trimmed stdout of a successful git call, `None` when git exits non-zero
    /// (an unknown revision, or no matching tag).
    fn try_git(&self, args: &[&str]) -> Result<Option<String>> {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo_root)
            .stderr(Stdio::null())
            .output()
            .with_context(|| format!("failed to spawn `git {}`", args.join(" ")))?;
        if !output.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((!text.is_empty()).then_some(text))
    }
}

impl Revisions for GitRevisions<'_> {
    fn commit(&self, rev: &str) -> Result<Option<String>> {
        self.try_git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ])
    }

    fn nearest_release_tag(&self, rev: &str) -> Result<Option<String>> {
        self.try_git(&[
            "describe",
            "--tags",
            "--abbrev=0",
            "--match",
            RELEASE_TAG_GLOB,
            rev,
        ])
    }
}

/// The commits one release's notes cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesRange {
    /// Commit of the previous release tag; `None` for the first release.
    pub previous: Option<String>,
    /// Last commit of the release.
    pub end: String,
    /// The release tag already exists (`end` is its commit), so git-cliff
    /// names the section after it and needs no `--tag`.
    pub tagged: bool,
}

impl NotesRange {
    /// The revision the notes end at outside a released tag: the pipeline
    /// commit in CI (`CI_COMMIT_SHA`), else `HEAD`.
    pub fn target(ci_commit_sha: Option<String>) -> String {
        ci_commit_sha
            .map(|sha| sha.trim().to_string())
            .filter(|sha| !sha.is_empty())
            .unwrap_or_else(|| "HEAD".to_string())
    }

    /// Selects the range for `version` (`X.Y.Z`, no `v`). An existing `v<version>`
    /// tag is rendered as released: from the release tag before it to the tag.
    /// Otherwise (or with no version) the unreleased commits are rendered: from
    /// the nearest release tag reachable from `target` to `target`.
    pub fn select(revisions: &dyn Revisions, version: Option<&str>, target: &str) -> Result<Self> {
        if let Some(version) = version {
            let tag = format!("v{version}");
            if let Some(end) = revisions.commit(&format!("refs/tags/{tag}"))? {
                let previous = Self::tag_commit(revisions, &format!("{end}^"))?;
                return Ok(Self {
                    previous,
                    end,
                    tagged: true,
                });
            }
        }
        let end = revisions
            .commit(target)?
            .with_context(|| format!("`{target}` does not resolve to a commit"))?;
        let previous = Self::tag_commit(revisions, &end)?;
        Ok(Self {
            previous,
            end,
            tagged: false,
        })
    }

    /// Commit of the nearest release tag reachable from `rev`.
    fn tag_commit(revisions: &dyn Revisions, rev: &str) -> Result<Option<String>> {
        let Some(tag) = revisions.nearest_release_tag(rev)? else {
            return Ok(None);
        };
        let sha = revisions
            .commit(&format!("refs/tags/{tag}"))?
            .with_context(|| format!("release tag `{tag}` does not resolve to a commit"))?;
        Ok(Some(sha))
    }

    /// The git-cliff range argument.
    pub fn cliff_range(&self) -> String {
        match &self.previous {
            Some(previous) => format!("{previous}..{}", self.end),
            None => self.end.clone(),
        }
    }
}

/// One release's notes as `cargo xtask version notes` prints them.
pub struct ReleaseSection;

impl ReleaseSection {
    /// Shown when the range holds no listed change.
    pub const EMPTY: &'static str = "Maintenance release with internal improvements";

    /// git-cliff's section without its `## [version] - date` heading (the
    /// release page and the changelog each add their own), group headings
    /// raised from `###` to `##`, trimmed, LF line endings, or [`Self::EMPTY`]
    /// when nothing is listed.
    pub fn normalise(raw: &str) -> String {
        let text = raw.replace("\r\n", "\n");
        let text = text.trim();
        let body = match text.split_once('\n') {
            Some((first, rest)) if first.starts_with("## [") => rest,
            None if text.starts_with("## [") => "",
            _ => text,
        };
        let lines: Vec<String> = body
            .trim()
            .lines()
            .map(|line| match line.strip_prefix("### ") {
                Some(group) => format!("## {group}"),
                None => line.to_string(),
            })
            .collect();
        if lines.is_empty() {
            Self::EMPTY.to_string()
        } else {
            lines.join("\n")
        }
    }
}

/// The short plain-text notes `latest.json` carries for the app's Updates
/// view, which shows them as plain text (no markdown).
pub struct UpdateSummary;

/// One listed change of a section.
struct Entry {
    group: String,
    message: String,
    breaking: bool,
}

impl UpdateSummary {
    /// Releases with at most this many changes list them; larger ones are
    /// summarised as counts per group.
    pub const MAX_ENTRIES: usize = 5;
    /// A listed change longer than this is cut with "...".
    pub const MAX_ENTRY_CHARS: usize = 120;
    /// The `cliff.toml` group every breaking commit is listed under.
    const BREAKING_GROUP: &'static str = "Breaking changes";

    pub fn from_section(section: &str, release_url: &str) -> String {
        let entries = Self::entries(section);
        let mut lines: Vec<String> = Vec::new();
        if entries.len() > Self::MAX_ENTRIES {
            lines.push(Self::counts(&entries));
        } else {
            for entry in &entries {
                let suffix = if entry.breaking { " (breaking)" } else { "" };
                lines.push(format!(
                    "- {}{suffix}",
                    Self::truncate(&entry.message, Self::MAX_ENTRY_CHARS)
                ));
            }
        }
        lines.push(format!("Release notes: {release_url}"));
        lines.join("\n")
    }

    /// `- **Scope:** Message ([sha](url))` lines per `## Group`. The scope
    /// (it names code areas) and the commit link are dropped.
    fn entries(section: &str) -> Vec<Entry> {
        let mut group = String::new();
        let mut entries = Vec::new();
        for line in section.lines() {
            if let Some(heading) = line.strip_prefix("## ") {
                group = heading.trim().to_string();
                continue;
            }
            let Some(rest) = line.strip_prefix("- ") else {
                continue;
            };
            entries.push(Entry {
                group: group.clone(),
                message: Self::plain(rest).to_string(),
                breaking: group == Self::BREAKING_GROUP,
            });
        }
        entries
    }

    /// An entry without its `**Scope:** ` prefix and trailing commit link.
    fn plain(entry: &str) -> &str {
        let entry = entry
            .strip_prefix("**")
            .and_then(|scoped| scoped.split_once(":** "))
            .map_or(entry, |(_, message)| message);
        match entry.rsplit_once(" ([") {
            Some((message, link)) if link.contains("](") && link.ends_with("))") => message,
            _ => entry,
        }
        .trim()
    }

    /// "15 new features, 3 fixes and 5 performance improvements.", groups in
    /// section order.
    fn counts(entries: &[Entry]) -> String {
        let mut groups: Vec<(&str, usize)> = Vec::new();
        for entry in entries {
            match groups.iter_mut().find(|(name, _)| *name == entry.group) {
                Some((_, count)) => *count += 1,
                None => groups.push((&entry.group, 1)),
            }
        }
        let parts: Vec<String> = groups
            .iter()
            .map(|(group, count)| format!("{count} {}", Self::noun(group, *count)))
            .collect();
        let mut sentence = match parts.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => String::new(),
        };
        sentence.push('.');
        sentence
    }

    fn noun(group: &str, count: usize) -> String {
        let (one, many) = match group {
            Self::BREAKING_GROUP => ("breaking change", "breaking changes"),
            "New features" => ("new feature", "new features"),
            "Fixes" => ("fix", "fixes"),
            "Performance" => ("performance improvement", "performance improvements"),
            other => return format!("{} change(s)", other.to_lowercase()),
        };
        let word = if count == 1 { one } else { many };
        word.to_string()
    }

    fn truncate(text: &str, max_chars: usize) -> String {
        if text.chars().count() <= max_chars {
            return text.to_string();
        }
        let cut: String = text.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{}...", cut.trim_end())
    }
}

/// Runs the pinned git-cliff against the repository's `cliff.toml`.
pub struct GitCliff<'a> {
    pub repo_root: &'a Path,
}

impl GitCliff<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new("git-cliff");
        command
            .arg("--config")
            .arg(self.repo_root.join("cliff.toml"))
            .arg("--repository")
            .arg(self.repo_root)
            .arg("--offline")
            .current_dir(self.repo_root)
            .env("NO_COLOR", "1")
            .env("RELEASE_NOTES_COMMIT_URL", COMMIT_URL);
        command
    }

    fn spawn_error(error: std::io::Error) -> anyhow::Error {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow::anyhow!(
                "git-cliff not found - install it with `cargo install --locked git-cliff@{GIT_CLIFF_VERSION}`"
            )
        } else {
            anyhow::Error::new(error).context("failed to spawn git-cliff")
        }
    }

    /// Warns when the installed git-cliff is not the pinned release (its
    /// output may then differ from what CI publishes).
    fn warn_on_version_drift(&self) -> Result<()> {
        let output = Command::new("git-cliff")
            .arg("--version")
            .output()
            .map_err(Self::spawn_error)?;
        let reported = String::from_utf8_lossy(&output.stdout);
        let installed = reported.split_whitespace().nth(1).unwrap_or("unknown");
        if installed != GIT_CLIFF_VERSION {
            eprintln!(
                "warning: git-cliff {installed} is installed, CI pins {GIT_CLIFF_VERSION} - output may differ"
            );
        }
        Ok(())
    }

    /// Release tag argument for an unreleased section, when a version is set.
    fn tag_args(command: &mut Command, tag: Option<&str>) {
        if let Some(tag) = tag {
            command.arg("--tag").arg(tag);
        }
    }

    /// The raw section for `range`; `tag` names unreleased commits.
    pub fn render_section(&self, range: &NotesRange, tag: Option<&str>) -> Result<String> {
        self.warn_on_version_drift()?;
        let mut command = self.command();
        command.args(["--strip", "header"]);
        Self::tag_args(&mut command, tag);
        command.arg(range.cliff_range());
        let output = command
            .stderr(Stdio::inherit())
            .output()
            .map_err(Self::spawn_error)?;
        if !output.status.success() {
            bail!(
                "git-cliff exited with {} for range {}",
                output.status,
                range.cliff_range()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Writes the full changelog to `output`; `tag` names unreleased commits.
    pub fn write_changelog(&self, output: &Path, tag: Option<&str>) -> Result<()> {
        self.warn_on_version_drift()?;
        let mut command = self.command();
        command.arg("--output").arg(output);
        Self::tag_args(&mut command, tag);
        let status = command.status().map_err(Self::spawn_error)?;
        if !status.success() {
            bail!("git-cliff exited with {status}");
        }
        Ok(())
    }
}

/// `cargo xtask changelog [--version X.Y.Z] [--output <file>]`.
pub fn run(repo_root: &Path, args: &[String]) -> Result<i32> {
    let mut version: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--version" => {
                let value = iter.next().context("changelog: --version needs a value")?;
                version = Some(crate::version::Version::parse(value)?.to_string());
            }
            "--output" => {
                output = Some(PathBuf::from(
                    iter.next().context("changelog: --output needs a value")?,
                ));
            }
            other => bail!(
                "changelog: unknown argument '{other}' (usage: cargo xtask changelog [--version X.Y.Z] [--output <file>])"
            ),
        }
    }
    // git-cliff runs in the repository root, so a relative --output is anchored
    // to the caller's directory here.
    let output = match output {
        Some(path) if path.is_relative() => std::env::current_dir()
            .context("changelog: cannot read the current directory")?
            .join(path),
        Some(path) => path,
        None => repo_root.join("CHANGELOG.md"),
    };
    let revisions = GitRevisions { repo_root };
    let tag = match &version {
        Some(version) => {
            let tag = format!("v{version}");
            let exists = revisions.commit(&format!("refs/tags/{tag}"))?.is_some();
            (!exists).then_some(tag)
        }
        None => None,
    };
    GitCliff { repo_root }.write_changelog(&output, tag.as_deref())?;
    eprintln!("changelog: wrote {}", output.display());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Revisions from fixed maps: `commits` maps a revision to its SHA,
    /// `tags` maps a revision to the nearest release tag `git describe` gives.
    #[derive(Default)]
    struct FakeRevisions {
        commits: HashMap<String, String>,
        tags: HashMap<String, String>,
    }

    impl FakeRevisions {
        fn commit(mut self, rev: &str, sha: &str) -> Self {
            self.commits.insert(rev.to_string(), sha.to_string());
            self
        }

        fn nearest(mut self, rev: &str, tag: &str) -> Self {
            self.tags.insert(rev.to_string(), tag.to_string());
            self
        }
    }

    impl Revisions for FakeRevisions {
        fn commit(&self, rev: &str) -> Result<Option<String>> {
            Ok(self.commits.get(rev).cloned())
        }

        fn nearest_release_tag(&self, rev: &str) -> Result<Option<String>> {
            Ok(self.tags.get(rev).cloned())
        }
    }

    #[test]
    fn target_prefers_ci_commit_sha_then_head() {
        assert_eq!(NotesRange::target(Some("abc123\n".into())), "abc123");
        assert_eq!(NotesRange::target(Some("  ".into())), "HEAD");
        assert_eq!(NotesRange::target(None), "HEAD");
    }

    #[test]
    fn first_release_without_tags_uses_the_lone_end_sha() {
        let revisions = FakeRevisions::default().commit("HEAD", "head1");
        let range = NotesRange::select(&revisions, Some("0.1.0"), "HEAD").unwrap();
        assert_eq!(
            range,
            NotesRange {
                previous: None,
                end: "head1".into(),
                tagged: false
            }
        );
        assert_eq!(range.cliff_range(), "head1");
    }

    #[test]
    fn unreleased_range_starts_at_the_nearest_release_tag() {
        let revisions = FakeRevisions::default()
            .commit("ci-sha", "ci-sha-full")
            .nearest("ci-sha-full", "v0.1.0")
            .commit("refs/tags/v0.1.0", "tag010");
        let range = NotesRange::select(&revisions, Some("0.2.0"), "ci-sha").unwrap();
        assert!(!range.tagged);
        assert_eq!(range.cliff_range(), "tag010..ci-sha-full");
    }

    #[test]
    fn no_version_renders_the_unreleased_commits() {
        let revisions = FakeRevisions::default()
            .commit("HEAD", "head1")
            .commit("refs/tags/v0.1.0", "tag010")
            .nearest("head1", "v0.1.0");
        let range = NotesRange::select(&revisions, None, "HEAD").unwrap();
        assert_eq!(range.cliff_range(), "tag010..head1");
    }

    #[test]
    fn existing_tag_renders_that_release_from_the_tag_before_it() {
        let revisions = FakeRevisions::default()
            .commit("HEAD", "head1")
            .commit("refs/tags/v0.2.0", "tag020")
            .commit("refs/tags/v0.1.0", "tag010")
            .nearest("tag020^", "v0.1.0")
            .nearest("head1", "v0.2.0");
        let range = NotesRange::select(&revisions, Some("0.2.0"), "HEAD").unwrap();
        assert!(range.tagged);
        assert_eq!(range.cliff_range(), "tag010..tag020");
    }

    #[test]
    fn first_tagged_release_has_no_previous_tag() {
        let revisions = FakeRevisions::default().commit("refs/tags/v0.1.0", "tag010");
        let range = NotesRange::select(&revisions, Some("0.1.0"), "HEAD").unwrap();
        assert!(range.tagged);
        assert_eq!(range.cliff_range(), "tag010");
    }

    #[test]
    fn unresolvable_target_or_tag_is_an_error() {
        let revisions = FakeRevisions::default();
        assert!(NotesRange::select(&revisions, None, "HEAD").is_err());
        let dangling = FakeRevisions::default()
            .commit("HEAD", "head1")
            .nearest("head1", "v0.1.0");
        assert!(NotesRange::select(&dangling, None, "HEAD").is_err());
    }

    #[test]
    fn normalise_drops_the_release_heading_and_trims() {
        let raw = "\r\n## [0.1.0] - 2026-12-02\r\n\r\n### New features\r\n\r\n- Thing\r\n\r\n";
        assert_eq!(ReleaseSection::normalise(raw), "## New features\n\n- Thing");
        assert_eq!(
            ReleaseSection::normalise("## [Unreleased]\n\n### Fixes\n\n- Fix"),
            "## Fixes\n\n- Fix"
        );
    }

    #[test]
    fn normalise_raises_every_group_heading() {
        assert_eq!(
            ReleaseSection::normalise("### Breaking changes\n\n- A\n\n### Fixes\n\n- B"),
            "## Breaking changes\n\n- A\n\n## Fixes\n\n- B"
        );
    }

    #[test]
    fn normalise_keeps_a_body_without_a_release_heading_whole() {
        let body = "## New features\n\n- Thing";
        assert_eq!(ReleaseSection::normalise(body), body);
    }

    #[test]
    fn normalise_substitutes_a_placeholder_when_nothing_is_listed() {
        for raw in ["", "## [0.2.0] - 2027-01-01\n\n", "## [Unreleased]"] {
            assert_eq!(ReleaseSection::normalise(raw), ReleaseSection::EMPTY);
        }
    }

    #[test]
    fn summary_lists_a_small_release_as_plain_text() {
        let section = "## Breaking changes\n\n- **Net:** Drop the old route. Re-add your targets ([abc1234](https://x/-/commit/abc1234def))\n\n## New features\n\n- **Log viewer:** Add a filter (by level) ([0123abc](https://x/-/commit/0123abc))\n\n## Fixes\n\n- Handle timeouts ([fedcba9](https://x/-/commit/fedcba9))";
        let summary = UpdateSummary::from_section(section, "https://x/-/releases/v0.2.0");
        assert_eq!(
            summary,
            "- Drop the old route. Re-add your targets (breaking)\n- Add a filter (by level)\n- Handle timeouts\nRelease notes: https://x/-/releases/v0.2.0"
        );
        assert!(!summary.contains("**") && !summary.contains("]("));
    }

    #[test]
    fn summary_counts_a_large_release_per_group() {
        let mut section = String::from("## New features\n\n");
        for index in 0..4 {
            section.push_str(&format!("- **App:** Feature {index}\n"));
        }
        section.push_str("\n## Fixes\n\n- Fix one\n\n## Performance\n\n- Faster\n");
        assert_eq!(
            UpdateSummary::from_section(&section, "U"),
            "4 new features, 1 fix and 1 performance improvement.\nRelease notes: U"
        );
    }

    #[test]
    fn summary_counts_breaking_changes_and_plural_nouns() {
        let section = "## Breaking changes\n\n- A\n- B\n\n## New features\n\n- C\n\n## Fixes\n\n- D\n- E\n\n## Performance\n\n- F\n- G";
        assert_eq!(
            UpdateSummary::from_section(section, "U"),
            "2 breaking changes, 1 new feature, 2 fixes and 2 performance improvements.\nRelease notes: U"
        );
    }

    #[test]
    fn summary_of_an_empty_section_is_the_link_only() {
        assert_eq!(
            UpdateSummary::from_section(ReleaseSection::EMPTY, "U"),
            "Release notes: U"
        );
    }

    #[test]
    fn summary_truncates_long_entries() {
        let long = "x".repeat(200);
        let summary = UpdateSummary::from_section(&format!("## New features\n\n- {long}"), "U");
        let first = summary.lines().next().unwrap();
        assert_eq!(first.chars().count(), 2 + UpdateSummary::MAX_ENTRY_CHARS);
        assert!(first.ends_with("..."));
    }
}
