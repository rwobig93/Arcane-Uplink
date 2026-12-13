//! Normalises file paths for display, copying and handing to the shell.

use std::borrow::Cow;

/// Windows reports some paths in the extended-length form (`\\?\C:\...`); users never
/// expect to see that prefix.
pub struct DisplayPath;

impl DisplayPath {
    const VERBATIM: &'static str = r"\\?\";
    const VERBATIM_UNC: &'static str = r"\\?\UNC\";

    /// Strips the `\\?\` prefix from drive paths (`\\?\C:\x` becomes `C:\x`) and rewrites
    /// `\\?\UNC\srv\share` to `\\srv\share`. Device forms (`\\?\Volume{..}`,
    /// `\\?\GLOBALROOT`, `\\.\`) and every other path are returned unchanged.
    pub fn normalise(path: &str) -> Cow<'_, str> {
        if let Some(rest) = Self::strip_prefix_ignore_case(path, Self::VERBATIM_UNC) {
            if !rest.is_empty() {
                return Cow::Owned(format!(r"\\{rest}"));
            }
            return Cow::Borrowed(path);
        }
        if let Some(rest) = path.strip_prefix(Self::VERBATIM) {
            let bytes = rest.as_bytes();
            let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
            if drive {
                return Cow::Borrowed(rest);
            }
        }
        Cow::Borrowed(path)
    }

    fn strip_prefix_ignore_case<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
        let head = path.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix)
            .then(|| &path[prefix.len()..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_the_verbatim_prefix_from_drive_paths() {
        assert_eq!(
            DisplayPath::normalise(r"\\?\C:\Windows\x.exe"),
            r"C:\Windows\x.exe"
        );
        assert_eq!(DisplayPath::normalise(r"\\?\d:\"), r"d:\");
    }

    #[test]
    fn rewrites_unc_paths() {
        assert_eq!(
            DisplayPath::normalise(r"\\?\UNC\srv\share\f.txt"),
            r"\\srv\share\f.txt"
        );
        assert_eq!(DisplayPath::normalise(r"\\?\unc\srv\share"), r"\\srv\share");
    }

    #[test]
    fn leaves_device_and_other_paths_untouched() {
        for path in [
            r"\\?\Volume{1234}\x",
            r"\\?\GLOBALROOT\Device\X",
            r"\\.\PhysicalDrive0",
            r"\\?\UNC\",
            r"C:\plain",
            r"\\srv\share",
            "/usr/bin/x",
            "",
            "é",
        ] {
            assert!(
                matches!(DisplayPath::normalise(path), Cow::Borrowed(p) if p == path),
                "{path}"
            );
        }
    }
}
