//! `cargo xtask version` - computes the next semver from Conventional
//! Commits since the latest `v*` tag and stamps it into every version field
//! and implements the `cargo xtask version` CLI contract exactly.
//!
//! Split in two halves on purpose:
//!   - [`VersionPlanner`] and the `stamp_*`/`extract_*`/`locate_*` free
//!     functions are pure string/data transforms with no I/O, so every rule
//!     (Conventional Commit classification, the 0.x breaking-change rule,
//!     no-tag/nothing-to-release outcomes, and the file-stamping text
//!     surgery) is unit-tested directly against fixtures below.
//!   - [`GitHistory`] and [`WorkspaceFiles`] do the actual git subprocess
//!     calls and file reads/writes, translating real repo state into the
//!     pure types above and back.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

#[path = "version_notes.rs"]
mod notes;

/// A parsed `major.minor.patch` version. No pre-release/build metadata -
/// every version field this project stamps (`Cargo.toml`) is a plain `X.Y.Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Parses `"X.Y.Z"`, tolerating a leading `v` (git tag names).
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        let trimmed = trimmed.strip_prefix('v').unwrap_or(trimmed);
        let mut parts = trimmed.splitn(3, '.');
        let major = parts
            .next()
            .filter(|s| !s.is_empty())
            .with_context(|| format!("'{input}' is missing a major version component"))?;
        let minor = parts
            .next()
            .filter(|s| !s.is_empty())
            .with_context(|| format!("'{input}' is missing a minor version component"))?;
        let patch = parts
            .next()
            .filter(|s| !s.is_empty())
            .with_context(|| format!("'{input}' is missing a patch version component"))?;
        Ok(Self {
            major: major
                .parse()
                .with_context(|| format!("'{input}' has an invalid major version '{major}'"))?,
            minor: minor
                .parse()
                .with_context(|| format!("'{input}' has an invalid minor version '{minor}'"))?,
            patch: patch
                .parse()
                .with_context(|| format!("'{input}' has an invalid patch version '{patch}'"))?,
        })
    }

    fn bump_patch(self) -> Self {
        Self {
            patch: self.patch + 1,
            ..self
        }
    }

    fn bump_minor(self) -> Self {
        Self {
            minor: self.minor + 1,
            patch: 0,
            ..self
        }
    }

    fn bump_major(self) -> Self {
        Self {
            major: self.major + 1,
            minor: 0,
            patch: 0,
        }
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// One commit's header (`type(scope)!: subject`) plus whether its footer
/// carries a `BREAKING CHANGE:`/`BREAKING-CHANGE:` marker, parsed without
/// any git I/O so it is directly fixture-testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommit {
    pub commit_type: String,
    pub scope: Option<String>,
    pub breaking: bool,
    /// `true` only when the header matches Conventional Commits'
    /// `type(scope)?!?: subject` grammar (lowercase type, non-empty scope
    /// when parens are present, non-empty subject after the colon).
    pub conforms: bool,
    /// The version named by a `Release-As: X.Y.Z` footer, when well-formed.
    pub release_as: Option<Version>,
    /// The raw value of a `Release-As:` footer that is not a valid
    /// `X.Y.Z`, so `version lint` can reject it instead of silently
    /// skipping the override.
    pub release_as_invalid: Option<String>,
}

/// How much a single commit contributes to the next release, ordered so the
/// highest-impact commit across a range decides the whole bump (`Ord`'s
/// derive uses declaration order: `None < Patch < Minor < Breaking`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReleaseImpact {
    None,
    Patch,
    Minor,
    Breaking,
}

/// What `version next` should print/exit with, decided purely from a base
/// version, the declared workspace version and a commit list - no git or
/// file I/O, see [`VersionPlanner::plan_next`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextOutcome {
    Version(Version),
    NothingToRelease,
}

/// Pure Conventional Commits classification and semver bump rules: the
/// classification/bump logic stays pure and git/file IO sits at the edges.
/// No field - every method takes exactly the data it needs, so
/// tests never have to construct a planner instance.
pub struct VersionPlanner;

impl VersionPlanner {
    /// Parses one commit's subject line and body into a [`ParsedCommit`].
    /// `body` is only consulted for a `BREAKING CHANGE:`/`BREAKING-CHANGE:`
    /// footer line (any line whose trimmed start matches, not just the
    /// last paragraph - real footers are the last paragraph, but accepting
    /// the marker anywhere in the body is simpler and never mis-fires).
    pub fn parse_commit(subject: &str, body: &str) -> ParsedCommit {
        let breaking_footer = body.lines().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("BREAKING CHANGE:") || trimmed.starts_with("BREAKING-CHANGE:")
        });
        let (release_as, release_as_invalid) = Self::parse_release_as(body);

        let Some(colon) = subject.find(':') else {
            return ParsedCommit {
                commit_type: String::new(),
                scope: None,
                breaking: breaking_footer,
                conforms: false,
                release_as,
                release_as_invalid,
            };
        };
        let (prefix, rest) = subject.split_at(colon);
        // Conventional Commits requires exactly one space then a
        // non-empty description after the colon.
        let after_colon = &rest[1..];
        if !after_colon.starts_with(' ') || after_colon.trim().is_empty() {
            return ParsedCommit {
                commit_type: String::new(),
                scope: None,
                breaking: breaking_footer,
                conforms: false,
                release_as,
                release_as_invalid,
            };
        }

        let mut core = prefix;
        let mut header_breaking = false;
        if let Some(stripped) = core.strip_suffix('!') {
            header_breaking = true;
            core = stripped;
        }

        let (commit_type, scope, scope_ok) = match core.find('(') {
            Some(open) if open > 0 && core.ends_with(')') => {
                let scope_str = &core[open + 1..core.len() - 1];
                let scope_ok = !scope_str.is_empty();
                (
                    core[..open].to_string(),
                    scope_ok.then(|| scope_str.to_string()),
                    scope_ok,
                )
            }
            Some(_) => (core.to_string(), None, false),
            None => (core.to_string(), None, true),
        };
        let type_valid =
            !commit_type.is_empty() && commit_type.chars().all(|c| c.is_ascii_lowercase());

        ParsedCommit {
            commit_type,
            scope,
            breaking: header_breaking || breaking_footer,
            conforms: type_valid && scope_ok,
            release_as,
            release_as_invalid,
        }
    }

    /// Reads the last `Release-As:` trailer line in `body`. Returns the
    /// version when it is a plain `X.Y.Z` (no `v` prefix), or the raw value
    /// when it is not.
    fn parse_release_as(body: &str) -> (Option<Version>, Option<String>) {
        const KEY: &str = "release-as:";
        let value = body.lines().rev().find_map(|line| {
            let trimmed = line.trim();
            let head = trimmed.get(..KEY.len())?;
            head.eq_ignore_ascii_case(KEY)
                .then(|| trimmed[KEY.len()..].trim())
        });
        match value {
            None => (None, None),
            Some(raw) => match Version::parse(raw) {
                Ok(version) if !raw.starts_with('v') => (Some(version), None),
                _ => (None, Some(raw.to_string())),
            },
        }
    }

    /// One commit's release impact. Breaking (header `!` or footer) always
    /// wins regardless of type - the 0.x major-vs-minor decision happens
    /// later in [`Self::bump`], once the current version is known.
    pub fn classify(commit: &ParsedCommit) -> ReleaseImpact {
        if commit.breaking {
            return ReleaseImpact::Breaking;
        }
        match commit.commit_type.as_str() {
            "feat" => ReleaseImpact::Minor,
            "fix" | "perf" | "refactor" => ReleaseImpact::Patch,
            // docs/ci/chore/test/style/build, any other/unknown type, and
            // non-conforming subjects all contribute no release.
            _ => ReleaseImpact::None,
        }
    }

    /// The highest impact across a commit range - `None` if the range is
    /// empty or every commit is release-impact-`None`.
    pub fn overall_impact<'a>(
        commits: impl IntoIterator<Item = &'a ParsedCommit>,
    ) -> ReleaseImpact {
        commits
            .into_iter()
            .map(Self::classify)
            .max()
            .unwrap_or(ReleaseImpact::None)
    }

    /// Applies one impact to `current`, honouring the 0.x rule: while the
    /// major version is still 0, a breaking change bumps minor (not major)
    /// instead. Returns `None` for
    /// [`ReleaseImpact::None`] (nothing to release).
    pub fn bump(current: Version, impact: ReleaseImpact) -> Option<Version> {
        match impact {
            ReleaseImpact::None => None,
            ReleaseImpact::Patch => Some(current.bump_patch()),
            ReleaseImpact::Minor => Some(current.bump_minor()),
            ReleaseImpact::Breaking => Some(if current.major == 0 {
                current.bump_minor()
            } else {
                current.bump_major()
            }),
        }
    }

    /// The highest `Release-As:` version in `commits` that is strictly above
    /// `base`.
    pub fn release_override(base: Version, commits: &[ParsedCommit]) -> Option<Version> {
        commits
            .iter()
            .filter_map(|commit| commit.release_as)
            .filter(|version| *version > base)
            .max()
    }

    /// `Release-As:` versions in `commits` that are not above `base` and so
    /// are ignored by [`Self::release_override`].
    pub fn ignored_overrides(base: Version, commits: &[ParsedCommit]) -> Vec<Version> {
        commits
            .iter()
            .filter_map(|commit| commit.release_as)
            .filter(|version| *version <= base)
            .collect()
    }

    /// `version next`'s whole decision, pure: no tag -> the declared
    /// version; a `Release-As:` footer above the tag -> that version; a tag
    /// but no release-worthy commit since it -> nothing to release;
    /// otherwise the tag's version bumped by the highest impact in
    /// `commits`.
    pub fn plan_next(
        tag_version: Option<Version>,
        declared_version: Version,
        commits: &[ParsedCommit],
    ) -> NextOutcome {
        let Some(base) = tag_version else {
            return NextOutcome::Version(declared_version);
        };
        if let Some(forced) = Self::release_override(base, commits) {
            return NextOutcome::Version(forced);
        }
        match Self::bump(base, Self::overall_impact(commits)) {
            Some(next) => NextOutcome::Version(next),
            None => NextOutcome::NothingToRelease,
        }
    }

    /// The highest `vX.Y.Z` among `tags` when `declared` is below it. Other
    /// tag shapes are ignored.
    pub fn newer_release<'a>(
        declared: Version,
        tags: impl IntoIterator<Item = &'a str>,
    ) -> Option<Version> {
        tags.into_iter()
            .filter_map(|tag| Version::parse(tag.strip_prefix('v')?).ok())
            .max()
            .filter(|newest| *newest > declared)
    }

    /// `version lint`'s check: which `(label, subject)` pairs are not
    /// Conventional Commits, formatted as `"<label>: <subject>"`. Merge
    /// commits are expected to already be excluded by the caller (via `git
    /// log --no-merges`), not filtered here.
    pub fn non_conforming<'a>(
        subjects: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Vec<String> {
        subjects
            .into_iter()
            .filter(|(_, subject)| !Self::parse_commit(subject, "").conforms)
            .map(|(label, subject)| format!("{label}: {subject}"))
            .collect()
    }
}

/// Byte offsets of the opening and closing `"` around a bare-key TOML
/// `version = "..."` value on one line, or `None` if `line` is not such a
/// line. Rejects `version.workspace = true` and any `version<word-char>...`
/// key by requiring the character right after `version` to not be
/// alphanumeric/`_`/`.`.
fn locate_toml_version_value(line: &str) -> Option<(usize, usize)> {
    let trimmed_start = line.trim_start();
    let after_key = trimmed_start.strip_prefix("version")?;
    if after_key.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    let after_eq = after_key.trim_start().strip_prefix('=')?;
    let after_eq_trimmed = after_eq.trim_start();
    if !after_eq_trimmed.starts_with('"') {
        return None;
    }
    let indent_len = line.len() - trimmed_start.len();
    let quote_open = indent_len + (trimmed_start.len() - after_eq_trimmed.len());
    let quote_close_rel = line[quote_open + 1..].find('"')?;
    Some((quote_open, quote_open + 1 + quote_close_rel))
}

/// Replaces the first bare-key `version = "..."` value found inside the
/// TOML section whose header line equals `section_header` exactly (e.g.
/// `"[workspace.package]"`), leaving every other byte - indentation,
/// quoting style, comments, other sections, line endings - untouched. Splits
/// with [`str::split_inclusive`] on `'\n'` precisely so `\r\n` line endings
/// survive unchanged (this repo's `Cargo.toml`/`Cargo.lock` are CRLF).
fn stamp_toml_version(contents: &str, section_header: &str, new_version: &str) -> Result<String> {
    let mut out = String::with_capacity(contents.len());
    let mut in_section = false;
    let mut replaced = false;
    for line in contents.split_inclusive('\n') {
        let trimmed_ws = line.trim();
        if trimmed_ws.starts_with('[') {
            in_section = trimmed_ws == section_header;
            out.push_str(line);
            continue;
        }
        if !replaced && in_section {
            if let Some((open, close)) = locate_toml_version_value(line) {
                out.push_str(&line[..=open]);
                out.push_str(new_version);
                out.push_str(&line[close..]);
                replaced = true;
                continue;
            }
        }
        out.push_str(line);
    }
    if replaced {
        Ok(out)
    } else {
        bail!("no `version = \"...\"` key found in {section_header}")
    }
}

/// Reads (without modifying) the same value [`stamp_toml_version`] would
/// replace.
fn extract_toml_version(contents: &str, section_header: &str) -> Result<String> {
    let mut in_section = false;
    for line in contents.split_inclusive('\n') {
        let trimmed_ws = line.trim();
        if trimmed_ws.starts_with('[') {
            in_section = trimmed_ws == section_header;
            continue;
        }
        if in_section {
            if let Some((open, close)) = locate_toml_version_value(line) {
                return Ok(line[open + 1..close].to_string());
            }
        }
    }
    bail!("no `version = \"...\"` key found in {section_header}")
}

/// Replaces the `version = "..."` line immediately following every
/// `name = "<pkg>"` line in a `Cargo.lock`, for every `pkg` in
/// `target_names` - i.e. the workspace member packages that inherit
/// `version.workspace = true` (`uplink-ebpf` is excluded from the root
/// workspace so it only appears in its own `Cargo.lock` - see
/// `CONTRIBUTING.md` "eBPF crate"). Errors if fewer matches were found than
/// `target_names` has entries, so a lockfile shape change (or a stale/wrong
/// target set) fails loudly instead of silently under-stamping.
fn stamp_cargo_lock(
    contents: &str,
    target_names: &BTreeSet<String>,
    new_version: &str,
) -> Result<String> {
    let mut out = String::with_capacity(contents.len());
    let mut awaiting_version_for: Option<&str> = None;
    let mut replaced_names = BTreeSet::new();
    for line in contents.split_inclusive('\n') {
        if let Some(name) = awaiting_version_for.take() {
            if let Some((open, close)) = locate_toml_version_value(line) {
                out.push_str(&line[..=open]);
                out.push_str(new_version);
                out.push_str(&line[close..]);
                replaced_names.insert(name.to_string());
                continue;
            }
        }
        let trimmed = line.trim();
        if let Some(name) = trimmed
            .strip_prefix("name = \"")
            .and_then(|s| s.strip_suffix('"'))
        {
            if let Some(target) = target_names.get(name) {
                awaiting_version_for = Some(target.as_str());
            }
        }
        out.push_str(line);
    }
    if replaced_names.len() == target_names.len() {
        Ok(out)
    } else {
        let missing: Vec<&String> = target_names.difference(&replaced_names).collect();
        bail!(
            "Cargo.lock: expected to update {} workspace member package(s), updated {} - missing: {missing:?}",
            target_names.len(),
            replaced_names.len()
        );
    }
}

/// Reads the `version` of the `[[package]]` entry named `package` in a
/// `Cargo.lock`; the read-only counterpart of [`stamp_cargo_lock`].
fn extract_cargo_lock_version(contents: &str, package: &str) -> Result<String> {
    let name_line = format!("name = \"{package}\"");
    let mut awaiting_version = false;
    for line in contents.split_inclusive('\n') {
        if awaiting_version {
            if let Some((open, close)) = locate_toml_version_value(line) {
                return Ok(line[open + 1..close].to_string());
            }
            awaiting_version = false;
        }
        if line.trim() == name_line {
            awaiting_version = true;
        }
    }
    bail!("Cargo.lock: no version found for package '{package}'")
}

/// Runs `git log`/`git describe` against a repo root, converting their
/// output into the plain data [`VersionPlanner`] consumes.
struct GitHistory<'a> {
    repo_root: &'a Path,
}

impl GitHistory<'_> {
    /// The latest `v*` tag reachable from `HEAD`
    /// (`git describe --tags --abbrev=0 --match "v[0-9]*"`), or `None` when
    /// no such tag exists yet (this is git's normal failure mode for that
    /// exact command, not distinguished further from other git failures).
    fn latest_tag(&self) -> Result<Option<String>> {
        let output = Command::new("git")
            .args(["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"])
            .current_dir(self.repo_root)
            .output()
            .context("failed to spawn `git describe`")?;
        if !output.status.success() {
            return Ok(None);
        }
        let tag = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((!tag.is_empty()).then_some(tag))
    }

    /// Every `v*` tag in the repository, one per line; empty when git cannot
    /// list them.
    fn release_tags(&self) -> String {
        Command::new("git")
            .args(["tag", "--list", "v[0-9]*"])
            .current_dir(self.repo_root)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default()
    }

    /// Commits in `range` (e.g. `"v1.2.3..HEAD"`), merge commits excluded
    /// (`--no-merges`), as `(hash, subject, body)` triples. Uses ASCII
    /// record/unit separators (`\x1e`/`\x1f`) around `%H`/`%s`/`%b` so a
    /// multi-line commit body can never be mistaken for a record boundary.
    fn commits(&self, range: &str) -> Result<Vec<(String, String, String)>> {
        const RS: char = '\u{1e}';
        const US: char = '\u{1f}';
        let format_arg = format!("--format={RS}%H{US}%s{US}%b");
        let output = Command::new("git")
            .args(["log", range, "--no-merges", &format_arg])
            .current_dir(self.repo_root)
            .output()
            .with_context(|| format!("failed to spawn `git log {range} --no-merges`"))?;
        if !output.status.success() {
            bail!(
                "`git log {range} --no-merges` exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut commits = Vec::new();
        for record in stdout.split(RS) {
            if record.is_empty() {
                continue;
            }
            let mut fields = record.splitn(3, US);
            let hash = fields.next().unwrap_or_default().to_string();
            let subject = fields.next().unwrap_or_default().to_string();
            let body = fields
                .next()
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string();
            commits.push((hash, subject, body));
        }
        Ok(commits)
    }
}

/// The four files that independently declare a version, plus `Cargo.lock`.
struct WorkspaceFiles<'a> {
    repo_root: &'a Path,
}

impl WorkspaceFiles<'_> {
    fn workspace_cargo_toml(&self) -> PathBuf {
        self.repo_root.join("Cargo.toml")
    }

    fn ebpf_cargo_toml(&self) -> PathBuf {
        self.repo_root.join("crates/uplink-ebpf/Cargo.toml")
    }

    /// The eBPF crate's own lockfile (the crate is excluded from the
    /// workspace, so `--locked` builds there need this file stamped too).
    fn ebpf_cargo_lock(&self) -> PathBuf {
        self.repo_root.join("crates/uplink-ebpf/Cargo.lock")
    }

    fn cargo_lock(&self) -> PathBuf {
        self.repo_root.join("Cargo.lock")
    }

    /// The authoritative declared version - root `Cargo.toml`'s
    /// `[workspace.package] version`. `current` and `next`'s no-tag case
    /// both read this.
    fn declared_version(&self) -> Result<Version> {
        let path = self.workspace_cargo_toml();
        let contents =
            fs::read_to_string(&path).with_context(|| format!("reading '{}'", path.display()))?;
        Version::parse(&extract_toml_version(&contents, "[workspace.package]")?)
    }

    /// `version check`: fails if the declared versions disagree.
    fn check(&self) -> Result<Version> {
        let workspace = self.declared_version()?;
        let ebpf_path = self.ebpf_cargo_toml();
        let ebpf = extract_toml_version(
            &fs::read_to_string(&ebpf_path)
                .with_context(|| format!("reading '{}'", ebpf_path.display()))?,
            "[package]",
        )?;
        let ebpf_lock_path = self.ebpf_cargo_lock();
        let ebpf_lock = extract_cargo_lock_version(
            &fs::read_to_string(&ebpf_lock_path)
                .with_context(|| format!("reading '{}'", ebpf_lock_path.display()))?,
            "uplink-ebpf",
        )?;
        let workspace_str = workspace.to_string();
        let mismatched: Vec<String> = [
            ("crates/uplink-ebpf/Cargo.toml", &ebpf),
            ("crates/uplink-ebpf/Cargo.lock", &ebpf_lock),
        ]
        .into_iter()
        .filter(|(_, value)| *value != &workspace_str)
        .map(|(name, value)| format!("{name}={value}"))
        .collect();

        if mismatched.is_empty() {
            Ok(workspace)
        } else {
            bail!(
                "version check: declared versions disagree - Cargo.toml={workspace_str}, {}",
                mismatched.join(", ")
            );
        }
    }

    /// Names of every workspace member package whose own `Cargo.toml` has
    /// `version.workspace = true` (the set [`stamp_cargo_lock`] updates).
    /// Read from root `Cargo.toml`'s `members` list rather than hardcoded,
    /// so this stays correct if a member is ever added/removed. Globs
    /// (`foo/*`) and members whose manifest can't be read are skipped -
    /// none of today's members are globs, but `exclude` proves the syntax
    /// exists.
    fn member_package_names(&self) -> Result<BTreeSet<String>> {
        let root_path = self.workspace_cargo_toml();
        let root_contents = fs::read_to_string(&root_path)
            .with_context(|| format!("reading '{}'", root_path.display()))?;
        let mut names = BTreeSet::new();
        for member in Self::parse_members_list(&root_contents)? {
            if member.contains('*') {
                continue;
            }
            let manifest_path = self.repo_root.join(&member).join("Cargo.toml");
            let Ok(contents) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            if !contents
                .lines()
                .any(|line| line.trim() == "version.workspace = true")
            {
                continue;
            }
            if let Some(name) = Self::parse_package_name(&contents) {
                names.insert(name);
            }
        }
        Ok(names)
    }

    fn parse_members_list(contents: &str) -> Result<Vec<String>> {
        let members_key = contents
            .find("members")
            .context("Cargo.toml has no `members` key")?;
        let bracket_open = contents[members_key..]
            .find('[')
            .map(|offset| members_key + offset)
            .context("`members` has no opening `[`")?;
        let bracket_close = contents[bracket_open..]
            .find(']')
            .map(|offset| bracket_open + offset)
            .context("`members` has no closing `]`")?;
        Ok(contents[bracket_open + 1..bracket_close]
            .split(',')
            .filter_map(|entry| {
                let entry = entry.trim().trim_matches('"');
                (!entry.is_empty()).then(|| entry.to_string())
            })
            .collect())
    }

    fn parse_package_name(contents: &str) -> Option<String> {
        contents.lines().find_map(|line| {
            let rest = line
                .trim()
                .strip_prefix("name")?
                .trim_start()
                .strip_prefix('=')?;
            let rest = rest.trim_start().strip_prefix('"')?;
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
    }

    /// `version write X.Y.Z`: stamps every declared-version file plus
    /// `Cargo.lock`'s workspace member entries, and the `uplink-ebpf` entry
    /// in `crates/uplink-ebpf/Cargo.lock`.
    fn write_version(&self, new_version: Version) -> Result<()> {
        let new_version = new_version.to_string();
        Self::stamp_file(&self.workspace_cargo_toml(), |contents| {
            stamp_toml_version(contents, "[workspace.package]", &new_version)
        })?;
        Self::stamp_file(&self.ebpf_cargo_toml(), |contents| {
            stamp_toml_version(contents, "[package]", &new_version)
        })?;
        let member_names = self.member_package_names()?;
        Self::stamp_file(&self.cargo_lock(), |contents| {
            stamp_cargo_lock(contents, &member_names, &new_version)
        })?;
        let ebpf_names = BTreeSet::from(["uplink-ebpf".to_string()]);
        Self::stamp_file(&self.ebpf_cargo_lock(), |contents| {
            stamp_cargo_lock(contents, &ebpf_names, &new_version)
        })?;
        Ok(())
    }

    fn stamp_file(path: &Path, transform: impl FnOnce(&str) -> Result<String>) -> Result<()> {
        let contents =
            fs::read_to_string(path).with_context(|| format!("reading '{}'", path.display()))?;
        let updated = transform(&contents)
            .with_context(|| format!("stamping version in '{}'", path.display()))?;
        fs::write(path, updated).with_context(|| format!("writing '{}'", path.display()))
    }
}

/// Entry point called from `main.rs`'s `Some("version") => ...` arm.
/// `args` is everything after the literal `"version"` token, so `args[0]`
/// is the subcommand (`current`/`next`/`write`/`check`/`lint`). Returns the
/// process exit code to use on success (0 or `next`'s 3); any `Err` (bad
/// usage, git/file failure, `lint` finding non-Conventional subjects) is
/// propagated by the caller's `?`, which `fn main`'s `Result<()>` turns
/// into exit code 1.
pub fn run(repo_root: &Path, args: &[String]) -> Result<i32> {
    let workspace = WorkspaceFiles { repo_root };
    let git = GitHistory { repo_root };
    let mut args = args.iter();

    match args.next().map(String::as_str) {
        Some("current") => {
            println!("{}", workspace.declared_version()?);
            Ok(0)
        }
        Some("next") => {
            let declared = workspace.declared_version()?;
            let tag = git.latest_tag()?;
            let tag_version = tag.as_deref().map(Version::parse).transpose()?;
            let commits = match &tag {
                Some(tag) => git
                    .commits(&format!("{tag}..HEAD"))?
                    .iter()
                    .map(|(_, subject, body)| VersionPlanner::parse_commit(subject, body))
                    .collect(),
                None => Vec::new(),
            };
            if let Some(base) = tag_version {
                for ignored in VersionPlanner::ignored_overrides(base, &commits) {
                    eprintln!(
                        "version next: ignoring Release-As: {ignored} - not above the latest tag {base}"
                    );
                }
            }
            match VersionPlanner::plan_next(tag_version, declared, &commits) {
                NextOutcome::Version(version) => {
                    println!("{version}");
                    Ok(0)
                }
                NextOutcome::NothingToRelease => {
                    eprintln!(
                        "version next: no release-worthy Conventional Commits since the latest \
                         tag - nothing to release"
                    );
                    Ok(3)
                }
            }
        }
        Some("write") => {
            let target = args
                .next()
                .context("usage: cargo xtask version write <X.Y.Z>")?;
            let version = Version::parse(target)?;
            workspace.write_version(version)?;
            eprintln!(
                "version write: stamped {version} into workspace Cargo.toml, \
                 crates/uplink-ebpf/Cargo.toml and both Cargo.lock files"
            );
            Ok(0)
        }
        Some("check") => {
            let version = workspace.check()?;
            eprintln!("version check: all declared versions agree on {version}");
            // A warning only: a clone without tags cannot tell.
            let tags = git.release_tags();
            if let Some(newest) = VersionPlanner::newer_release(version, tags.lines()) {
                eprintln!(
                    "warning: declared version {version} is behind the newest release tag \
                     v{newest}, so local builds offer it as an update - run \
                     `cargo xtask version write {newest}`"
                );
            }
            Ok(0)
        }
        Some("notes") => {
            let rest: Vec<String> = args.cloned().collect();
            notes::run(repo_root, &rest)
        }
        Some("lint") => {
            let range = args
                .next()
                .context("usage: cargo xtask version lint <rev-range> [--title \"<subject>\"]")?;
            let mut title: Option<String> = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--title" => {
                        title = Some(
                            args.next()
                                .context("version lint: --title needs a value")?
                                .clone(),
                        );
                    }
                    other => bail!("version lint: unknown argument '{other}'"),
                }
            }

            let commits = git.commits(range)?;
            let mut labelled: Vec<(String, String)> = commits
                .iter()
                .map(|(hash, subject, _)| (hash.chars().take(9).collect(), subject.clone()))
                .collect();
            if let Some(title) = &title {
                labelled.push(("--title".to_string(), title.clone()));
            }
            let borrowed: Vec<(&str, &str)> = labelled
                .iter()
                .map(|(label, subject)| (label.as_str(), subject.as_str()))
                .collect();
            let offenders = VersionPlanner::non_conforming(borrowed);

            let bad_footers: Vec<String> = commits
                .iter()
                .filter_map(|(hash, subject, body)| {
                    let parsed = VersionPlanner::parse_commit(subject, body);
                    parsed.release_as_invalid.map(|raw| {
                        let short: String = hash.chars().take(9).collect();
                        format!("{short}: Release-As: {raw}")
                    })
                })
                .collect();
            for footer in &bad_footers {
                eprintln!("version lint: malformed Release-As footer (expected X.Y.Z): {footer}");
            }

            if offenders.is_empty() && bad_footers.is_empty() {
                eprintln!(
                    "version lint: all {} commit subject(s) in '{range}' are Conventional Commits",
                    labelled.len()
                );
                Ok(0)
            } else {
                for offender in &offenders {
                    eprintln!("version lint: non-Conventional subject: {offender}");
                }
                bail!(
                    "version lint: {} non-Conventional commit subject(s) and {} malformed Release-As footer(s) found in '{range}'",
                    offenders.len(),
                    bad_footers.len()
                );
            }
        }
        _ => bail!(
            "usage: cargo xtask version <current|next|write <X.Y.Z>|check|notes [--version V] [--summary <url>]|lint <rev-range> \
             [--title \"<subject>\"]>"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZERO_ONE: Version = Version {
        major: 0,
        minor: 1,
        patch: 0,
    };

    fn v(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    // -- Version --------------------------------------------------------

    #[test]
    fn version_parses_plain_and_v_prefixed() {
        assert_eq!(
            Version::parse("1.2.3").unwrap(),
            Version {
                major: 1,
                minor: 2,
                patch: 3
            }
        );
        assert_eq!(
            Version::parse("v1.2.3").unwrap(),
            Version {
                major: 1,
                minor: 2,
                patch: 3
            }
        );
    }

    #[test]
    fn version_rejects_malformed_input() {
        assert!(Version::parse("1.2").is_err());
        assert!(Version::parse("1.2.x").is_err());
        assert!(Version::parse("").is_err());
    }

    // -- Classification: types, scopes, !, BREAKING CHANGE, non-conforming --

    #[test]
    fn parse_commit_recognizes_type_and_scope() {
        let parsed = VersionPlanner::parse_commit("feat(ui): add widget", "");
        assert_eq!(parsed.commit_type, "feat");
        assert_eq!(parsed.scope.as_deref(), Some("ui"));
        assert!(!parsed.breaking);
        assert!(parsed.conforms);
    }

    #[test]
    fn parse_commit_without_scope_conforms() {
        let parsed = VersionPlanner::parse_commit("fix: correct off-by-one", "");
        assert_eq!(parsed.commit_type, "fix");
        assert_eq!(parsed.scope, None);
        assert!(parsed.conforms);
    }

    #[test]
    fn parse_commit_detects_header_breaking_marker() {
        let parsed = VersionPlanner::parse_commit("fix!: change wire format", "");
        assert!(parsed.breaking);
        assert_eq!(parsed.commit_type, "fix");
        assert!(parsed.conforms);

        let scoped = VersionPlanner::parse_commit("fix(proto)!: change wire format", "");
        assert!(scoped.breaking);
        assert_eq!(scoped.scope.as_deref(), Some("proto"));
        assert!(scoped.conforms);
    }

    #[test]
    fn parse_commit_detects_breaking_change_footer() {
        let body = "Longer description of the change.\n\nBREAKING CHANGE: removes the old API.\n";
        let parsed = VersionPlanner::parse_commit("refactor: internal cleanup", body);
        assert!(parsed.breaking);
        assert!(parsed.conforms);

        let dashed = VersionPlanner::parse_commit(
            "refactor: internal cleanup",
            "BREAKING-CHANGE: also this spelling",
        );
        assert!(dashed.breaking);
    }

    #[test]
    fn parse_commit_flags_non_conforming_subjects() {
        let cases = [
            "quick fix with no type prefix",
            "Fix: capitalised type is not conventional commits",
            "feat(: unterminated scope",
            "feat(): empty scope",
            "feat:no space after colon",
            "feat: ",
        ];
        for subject in cases {
            let parsed = VersionPlanner::parse_commit(subject, "");
            assert!(
                !parsed.conforms,
                "expected '{subject}' to be non-conforming"
            );
        }
    }

    #[test]
    fn classify_maps_recognized_types_to_impact() {
        let feat = VersionPlanner::parse_commit("feat: add thing", "");
        assert_eq!(VersionPlanner::classify(&feat), ReleaseImpact::Minor);

        for ty in ["fix", "perf", "refactor"] {
            let commit = VersionPlanner::parse_commit(&format!("{ty}: change"), "");
            assert_eq!(VersionPlanner::classify(&commit), ReleaseImpact::Patch);
        }

        for ty in ["docs", "ci", "chore", "test", "style", "build"] {
            let commit = VersionPlanner::parse_commit(&format!("{ty}: change"), "");
            assert_eq!(VersionPlanner::classify(&commit), ReleaseImpact::None);
        }

        let breaking_chore = VersionPlanner::parse_commit("chore!: drop legacy config", "");
        assert_eq!(
            VersionPlanner::classify(&breaking_chore),
            ReleaseImpact::Breaking
        );
    }

    // -- Bump, including the 0.x rule ------------------------------------

    #[test]
    fn bump_patch_and_minor_are_unconditional() {
        let v = Version {
            major: 2,
            minor: 3,
            patch: 4,
        };
        assert_eq!(
            VersionPlanner::bump(v, ReleaseImpact::Patch),
            Some(Version {
                major: 2,
                minor: 3,
                patch: 5
            })
        );
        assert_eq!(
            VersionPlanner::bump(v, ReleaseImpact::Minor),
            Some(Version {
                major: 2,
                minor: 4,
                patch: 0
            })
        );
    }

    #[test]
    fn bump_breaking_bumps_major_once_past_0x() {
        let v = Version {
            major: 2,
            minor: 3,
            patch: 4,
        };
        assert_eq!(
            VersionPlanner::bump(v, ReleaseImpact::Breaking),
            Some(Version {
                major: 3,
                minor: 0,
                patch: 0
            })
        );
    }

    #[test]
    fn bump_breaking_bumps_minor_while_0x() {
        let v = Version {
            major: 0,
            minor: 3,
            patch: 4,
        };
        assert_eq!(
            VersionPlanner::bump(v, ReleaseImpact::Breaking),
            Some(Version {
                major: 0,
                minor: 4,
                patch: 0
            })
        );
    }

    #[test]
    fn bump_none_yields_no_version() {
        assert_eq!(VersionPlanner::bump(ZERO_ONE, ReleaseImpact::None), None);
    }

    // -- next: no-tag and nothing-to-release ------------------------------

    #[test]
    fn plan_next_no_tag_prints_declared_version() {
        let declared = Version {
            major: 0,
            minor: 1,
            patch: 0,
        };
        let outcome = VersionPlanner::plan_next(None, declared, &[]);
        assert_eq!(outcome, NextOutcome::Version(declared));
    }

    #[test]
    fn plan_next_nothing_to_release_when_only_no_release_commits() {
        let commits = vec![
            VersionPlanner::parse_commit("docs: fix typo", ""),
            VersionPlanner::parse_commit("chore: bump ci image", ""),
        ];
        let outcome = VersionPlanner::plan_next(
            Some(Version {
                major: 1,
                minor: 0,
                patch: 0,
            }),
            ZERO_ONE,
            &commits,
        );
        assert_eq!(outcome, NextOutcome::NothingToRelease);
    }

    #[test]
    fn plan_next_selects_highest_impact_across_commits() {
        let commits = vec![
            VersionPlanner::parse_commit("fix: small bug", ""),
            VersionPlanner::parse_commit("feat: new pillar", ""),
            VersionPlanner::parse_commit("chore: tidy", ""),
        ];
        let outcome = VersionPlanner::plan_next(
            Some(Version {
                major: 1,
                minor: 2,
                patch: 3,
            }),
            ZERO_ONE,
            &commits,
        );
        assert_eq!(
            outcome,
            NextOutcome::Version(Version {
                major: 1,
                minor: 3,
                patch: 0
            })
        );
    }

    // -- Release-As footer ---------------------------------------------------

    #[test]
    fn release_as_footer_is_parsed_from_the_body() {
        let parsed =
            VersionPlanner::parse_commit("chore: cut 1.0", "Notes.\n\nRelease-As: 1.0.0\n");
        assert_eq!(parsed.release_as, Some(v(1, 0, 0)));
        assert_eq!(parsed.release_as_invalid, None);
    }

    #[test]
    fn release_as_malformed_values_are_flagged() {
        for raw in ["1.0", "v1.0.0", "1.0.0-rc1", "soon", ""] {
            let parsed = VersionPlanner::parse_commit("chore: x", &format!("Release-As: {raw}"));
            assert_eq!(parsed.release_as, None, "{raw}");
            assert_eq!(parsed.release_as_invalid.as_deref(), Some(raw), "{raw}");
        }
    }

    #[test]
    fn plan_next_release_as_wins_over_the_0x_rule() {
        let commits = vec![
            VersionPlanner::parse_commit("feat!: big change", ""),
            VersionPlanner::parse_commit("chore: cut", "Release-As: 1.0.0"),
        ];
        let outcome = VersionPlanner::plan_next(Some(v(0, 5, 0)), ZERO_ONE, &commits);
        assert_eq!(outcome, NextOutcome::Version(v(1, 0, 0)));
    }

    #[test]
    fn plan_next_release_as_releases_even_without_release_worthy_commits() {
        let commits = vec![VersionPlanner::parse_commit(
            "chore: cut",
            "Release-As: 1.0.0",
        )];
        let outcome = VersionPlanner::plan_next(Some(v(0, 5, 0)), ZERO_ONE, &commits);
        assert_eq!(outcome, NextOutcome::Version(v(1, 0, 0)));
    }

    #[test]
    fn plan_next_highest_release_as_wins() {
        let commits = vec![
            VersionPlanner::parse_commit("chore: a", "Release-As: 1.0.0"),
            VersionPlanner::parse_commit("chore: b", "Release-As: 2.0.0"),
        ];
        let outcome = VersionPlanner::plan_next(Some(v(0, 5, 0)), ZERO_ONE, &commits);
        assert_eq!(outcome, NextOutcome::Version(v(2, 0, 0)));
    }

    #[test]
    fn plan_next_release_as_not_above_the_tag_is_ignored() {
        let commits = vec![
            VersionPlanner::parse_commit("fix: bug", ""),
            VersionPlanner::parse_commit("chore: stale", "Release-As: 1.0.0"),
        ];
        let base = v(1, 0, 0);
        assert_eq!(
            VersionPlanner::plan_next(Some(base), ZERO_ONE, &commits),
            NextOutcome::Version(v(1, 0, 1))
        );
        assert_eq!(
            VersionPlanner::ignored_overrides(base, &commits),
            vec![v(1, 0, 0)]
        );
    }

    // -- lint output -------------------------------------------------------

    #[test]
    fn newer_release_names_the_highest_tag_above_the_declared_version() {
        let tags = ["v0.9.0", "v1.10.0", "v1.9.0", "v2.0.0-rc.1", "nightly"];
        assert_eq!(
            VersionPlanner::newer_release(v(0, 5, 0), tags),
            Some(v(1, 10, 0))
        );
        assert_eq!(VersionPlanner::newer_release(v(1, 10, 0), tags), None);
        assert_eq!(VersionPlanner::newer_release(v(2, 0, 0), tags), None);
        assert_eq!(VersionPlanner::newer_release(v(0, 5, 0), []), None);
    }

    #[test]
    fn non_conforming_lists_only_offending_subjects() {
        let subjects = vec![
            ("abc1234", "feat: good commit"),
            ("abc5678", "bad commit no colon"),
            ("abc9999", "fix: also good"),
        ];
        let offenders = VersionPlanner::non_conforming(subjects);
        assert_eq!(offenders, vec!["abc5678: bad commit no colon".to_string()]);
    }

    #[test]
    fn non_conforming_empty_when_everything_conforms() {
        let subjects = vec![("a", "feat: one"), ("b", "fix(core): two")];
        assert!(VersionPlanner::non_conforming(subjects).is_empty());
    }

    // -- write: fixture round-trips ----------------------------------------

    #[test]
    fn stamp_toml_version_round_trips_workspace_cargo_toml() {
        let fixture = "[workspace]\r\nresolver = \"2\"\r\nmembers = [\r\n  \"xtask\",\r\n]\r\n\r\n[workspace.package]\r\nversion = \"0.1.0\"\r\nedition = \"2021\"\r\nlicense = \"MIT\"\r\n\r\n[workspace.dependencies]\r\ntokio = { version = \"1.47\", features = [\"rt-multi-thread\"] }\r\nserde_json = \"1.0\"\r\n";
        let updated = stamp_toml_version(fixture, "[workspace.package]", "1.4.0").unwrap();
        let expected = fixture.replace("version = \"0.1.0\"", "version = \"1.4.0\"");
        assert_eq!(updated, expected);
        // The dependency table's inline `version = "1.47"` must survive.
        assert!(updated.contains("tokio = { version = \"1.47\""));
        // Line endings preserved.
        assert!(updated.contains("\r\n"));
        assert!(!updated.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn stamp_toml_version_round_trips_ebpf_package_cargo_toml() {
        let fixture = "[package]\nname = \"uplink-ebpf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\naya-ebpf = \"0.2.1\"\n";
        let updated = stamp_toml_version(fixture, "[package]", "2.0.0").unwrap();
        assert_eq!(
            updated,
            fixture.replace("version = \"0.1.0\"", "version = \"2.0.0\"")
        );
    }

    #[test]
    fn stamp_toml_version_errors_when_section_missing() {
        let fixture = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";
        assert!(stamp_toml_version(fixture, "[workspace.package]", "9.9.9").is_err());
    }

    #[test]
    fn stamp_cargo_lock_updates_only_target_packages() {
        let fixture = "[[package]]\nname = \"anyhow\"\nversion = \"1.0.100\"\nsource = \"registry+https://example\"\n\n[[package]]\nname = \"uplink-core\"\nversion = \"0.1.0\"\ndependencies = [\n]\n\n[[package]]\nname = \"xtask\"\nversion = \"0.1.0\"\ndependencies = [\n]\n";
        let mut targets = BTreeSet::new();
        targets.insert("uplink-core".to_string());
        targets.insert("xtask".to_string());

        let updated = stamp_cargo_lock(fixture, &targets, "5.6.7").unwrap();

        assert!(updated.contains("name = \"anyhow\"\nversion = \"1.0.100\""));
        assert!(updated.contains("name = \"uplink-core\"\nversion = \"5.6.7\""));
        assert!(updated.contains("name = \"xtask\"\nversion = \"5.6.7\""));
    }

    #[test]
    fn stamp_cargo_lock_stamps_ebpf_lockfile_entry_and_keeps_crlf() {
        let fixture = "[[package]]\r\nname = \"aya-ebpf\"\r\nversion = \"0.1.1\"\r\n\r\n[[package]]\r\nname = \"uplink-ebpf\"\r\nversion = \"0.1.0\"\r\ndependencies = [\r\n \"aya-ebpf\",\r\n]\r\n";
        let targets = BTreeSet::from(["uplink-ebpf".to_string()]);
        let updated = stamp_cargo_lock(fixture, &targets, "0.1.2").unwrap();
        assert_eq!(
            updated,
            fixture.replace(
                "name = \"uplink-ebpf\"\r\nversion = \"0.1.0\"",
                "name = \"uplink-ebpf\"\r\nversion = \"0.1.2\""
            )
        );
        assert_eq!(
            extract_cargo_lock_version(&updated, "uplink-ebpf").unwrap(),
            "0.1.2"
        );
        assert_eq!(
            extract_cargo_lock_version(&updated, "aya-ebpf").unwrap(),
            "0.1.1"
        );
    }

    #[test]
    fn extract_cargo_lock_version_errors_for_unknown_package() {
        let fixture = "[[package]]\nname = \"xtask\"\nversion = \"0.1.0\"\n";
        assert!(extract_cargo_lock_version(fixture, "uplink-ebpf").is_err());
    }

    #[test]
    fn stamp_cargo_lock_errors_when_a_target_is_missing() {
        let fixture = "[[package]]\nname = \"xtask\"\nversion = \"0.1.0\"\n";
        let mut targets = BTreeSet::new();
        targets.insert("uplink-core".to_string());
        targets.insert("xtask".to_string());
        assert!(stamp_cargo_lock(fixture, &targets, "1.0.0").is_err());
    }
}
