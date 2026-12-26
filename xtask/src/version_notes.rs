//! `cargo xtask version notes [--version X.Y.Z] [--summary <release-url>]` -
//! one release's notes, rendered by git-cliff (`crate::changelog`).
//!
//! With `--version`, an existing `v<version>` tag is rendered as released
//! (from the release tag before it); otherwise the commits since the nearest
//! release tag up to `CI_COMMIT_SHA` (else `HEAD`) are rendered as that
//! version. Without `--version` the unreleased commits are rendered. The
//! release heading is left out (the release page adds its own) and each group
//! is a `##` section.
//!
//! `--summary` prints the short plain-text form `latest.json` carries instead.

use std::path::Path;

use anyhow::{bail, Context, Result};

use super::Version;
use crate::changelog::{GitCliff, GitRevisions, NotesRange, ReleaseSection, UpdateSummary};

/// Parsed `version notes` arguments.
#[derive(Debug, Default, PartialEq, Eq)]
struct NotesArgs {
    version: Option<String>,
    summary_url: Option<String>,
}

impl NotesArgs {
    fn parse(args: &[String]) -> Result<Self> {
        let mut parsed = Self::default();
        let mut iter = args.iter();
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--version" => {
                    let value = iter
                        .next()
                        .context("version notes: --version needs a value")?;
                    parsed.version = Some(Version::parse(value)?.to_string());
                }
                "--summary" => {
                    let url = iter
                        .next()
                        .context("version notes: --summary needs the release page URL")?;
                    parsed.summary_url = Some(url.clone());
                }
                other => bail!("version notes: unknown argument '{other}'"),
            }
        }
        Ok(parsed)
    }
}

/// `args` is everything after `notes`. Prints the notes to stdout.
pub(super) fn run(repo_root: &Path, args: &[String]) -> Result<i32> {
    let args = NotesArgs::parse(args)?;
    let target = NotesRange::target(std::env::var("CI_COMMIT_SHA").ok());
    let range = NotesRange::select(
        &GitRevisions { repo_root },
        args.version.as_deref(),
        &target,
    )?;
    let tag = match (&args.version, range.tagged) {
        (Some(version), false) => Some(format!("v{version}")),
        _ => None,
    };
    let raw = GitCliff { repo_root }.render_section(&range, tag.as_deref())?;
    let section = ReleaseSection::normalise(&raw);
    match &args.summary_url {
        Some(url) => println!("{}", UpdateSummary::from_section(&section, url)),
        None => println!("{section}"),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn parse_reads_version_and_summary() {
        let parsed =
            NotesArgs::parse(&strings(&["--version", "v0.2.0", "--summary", "https://x"])).unwrap();
        assert_eq!(
            parsed,
            NotesArgs {
                version: Some("0.2.0".into()),
                summary_url: Some("https://x".into()),
            }
        );
        assert_eq!(NotesArgs::parse(&[]).unwrap(), NotesArgs::default());
    }

    #[test]
    fn parse_rejects_bad_input() {
        assert!(NotesArgs::parse(&strings(&["--version"])).is_err());
        assert!(NotesArgs::parse(&strings(&["--version", "1.2"])).is_err());
        assert!(NotesArgs::parse(&strings(&["--summary"])).is_err());
        assert!(NotesArgs::parse(&strings(&["--bogus"])).is_err());
    }
}
