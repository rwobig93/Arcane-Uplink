//! Default regex patterns for event exclusions, generated from the path an
//! event is about. Text only: compiling and matching is
//! [`super::ExclusionMatcher`]'s job, so the generator works without a regex
//! engine and gives the agent and the app the same text.

/// Builds the default pattern of an [`super::EntityExclusion`] from an
/// event's path subject ([`super::ExclusionKey::subject`]).
///
/// A generated pattern is anchored (`^...$`) and matches the full text
/// literally, except that a version directory between the application root
/// and the binary matches any single path segment, so an exclusion survives
/// an update that installs into a new version directory. Windows paths get a
/// `(?i)` prefix, since their file system is case-insensitive.
pub struct ExclusionPattern;

/// Matches one path segment of either separator style.
const ANY_SEGMENT: &str = r"[^\\/]+";

/// Directory names that are locations shared by many applications, never an
/// application's own root. Compared ignoring ASCII case on Windows paths.
const GENERIC_DIRS: &[&str] = &[
    "Program Files",
    "Program Files (x86)",
    "Common Files",
    "ProgramData",
    "Users",
    "AppData",
    "Local",
    "LocalLow",
    "Roaming",
    "Programs",
    "Windows",
    "System32",
    "SysWOW64",
    "WindowsApps",
    "opt",
    "usr",
    "local",
    ".local",
    "bin",
    "sbin",
    "lib",
    "lib32",
    "lib64",
    "libexec",
    "share",
    "home",
    "snap",
    "var",
    "srv",
    "Applications",
];

/// Generic directories whose next segment is a user name, also skipped when
/// looking for the application root.
const USER_PARENT_DIRS: &[&str] = &["Users", "home"];

impl ExclusionPattern {
    /// The default pattern of a filesystem path. The application root is the
    /// first directory that is not a generic location (see `GENERIC_DIRS`,
    /// plus the user name below `Users` or `home`); a version directory
    /// strictly between it and the binary becomes a single-segment wildcard.
    /// The root is taken even when it looks like a version (`/opt/1.2/app`
    /// keeps `1.2`). When every directory is generic there is no root and
    /// every version directory before the binary is eligible; no generic
    /// name looks like a version, so such a path is only anchored and
    /// escaped.
    pub fn for_path(path: &str) -> String {
        let shape = PathShape::of(path);
        shape.anchored(shape.body())
    }

    /// The default pattern of a service hosted by the program at `path`,
    /// matching the `<program path>|<service>` subject of service events.
    /// Both parts are anchored, so the pattern does not match another
    /// service hosted by the same program.
    pub fn for_service(path: &str, service: &str) -> String {
        let shape = PathShape::of(path);
        let mut body = shape.body();
        body.push_str(r"\|");
        body.push_str(&Self::escape(service));
        shape.anchored(body)
    }

    /// The default pattern of a subject that is not a path: anchored and
    /// escaped, with no wildcard, so it matches exactly `text`.
    pub fn for_literal(text: &str) -> String {
        format!("^{}$", Self::escape(text))
    }

    /// `text` with every regex metacharacter escaped, so the result matches
    /// `text` literally. Escapes the same characters as `regex::escape`.
    pub fn escape(text: &str) -> String {
        let mut escaped = String::with_capacity(text.len());
        for c in text.chars() {
            if matches!(
                c,
                '\\' | '.'
                    | '+'
                    | '*'
                    | '?'
                    | '('
                    | ')'
                    | '|'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '^'
                    | '$'
                    | '#'
                    | '&'
                    | '-'
                    | '~'
            ) {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        escaped
    }

    /// Whether a path segment names a version directory. The rule: a core of
    /// two or more dot-separated digit groups (`1.2`, `1.0.9`, `120.0.1.4`),
    /// optionally preceded by `v` (`v2.0`) or by a `<word>-` prefix
    /// (`app-1.0.9`), and optionally followed by a `-<suffix>` tail
    /// (`2.0.0-beta`). A word is ASCII letters, digits, `_`, `.` or `-`; a
    /// suffix is non-empty and of the same characters. Plain names (`bin`)
    /// and names with digits outside such a core (`x86`, `lib64`) are not
    /// versions.
    pub fn is_version_segment(segment: &str) -> bool {
        let is_word = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        };
        let core_ends_well = |start: usize| {
            let rest = &segment[start..];
            let Some(core_len) = Self::version_core_len(rest) else {
                return false;
            };
            let tail = &rest[core_len..];
            tail.is_empty() || tail.strip_prefix('-').is_some_and(is_word)
        };
        if core_ends_well(0) {
            return true;
        }
        if segment.starts_with(['v', 'V']) && core_ends_well(1) {
            return true;
        }
        segment
            .match_indices('-')
            .any(|(at, _)| is_word(&segment[..at]) && core_ends_well(at + 1))
    }

    /// Length of a leading `digits(.digits)+` run, or `None` when `text` does
    /// not start with one.
    fn version_core_len(text: &str) -> Option<usize> {
        let bytes = text.as_bytes();
        let digits_from = |start: usize| {
            bytes[start..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count()
        };
        let mut end = digits_from(0);
        if end == 0 {
            return None;
        }
        let mut groups = 1;
        while bytes.get(end) == Some(&b'.') {
            let next = digits_from(end + 1);
            if next == 0 {
                break;
            }
            end += 1 + next;
            groups += 1;
        }
        (groups >= 2).then_some(end)
    }
}

/// A path split into segments and the separator runs between them.
struct PathShape<'a> {
    windows: bool,
    tokens: Vec<Token<'a>>,
}

#[derive(Clone, Copy)]
enum Token<'a> {
    Segment(&'a str),
    Separator(&'a str),
}

impl<'a> PathShape<'a> {
    fn of(path: &'a str) -> Self {
        let windows = Self::is_windows(path);
        let is_separator = |c: char| c == '/' || (windows && c == '\\');
        let mut tokens = Vec::new();
        let mut start = 0;
        let mut in_separator = None;
        for (at, c) in path.char_indices() {
            let separator = is_separator(c);
            if in_separator.is_some_and(|previous| previous != separator) {
                tokens.push(Self::token(&path[start..at], !separator));
                start = at;
            }
            in_separator = Some(separator);
        }
        if let Some(separator) = in_separator {
            tokens.push(Self::token(&path[start..], separator));
        }
        Self { windows, tokens }
    }

    fn token(text: &'a str, separator: bool) -> Token<'a> {
        if separator {
            Token::Separator(text)
        } else {
            Token::Segment(text)
        }
    }

    /// A drive letter (`C:`), a UNC prefix (`\\server`) or any backslash
    /// separator marks a Windows path.
    fn is_windows(path: &str) -> bool {
        let bytes = path.as_bytes();
        let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        drive || path.starts_with(r"\\") || path.contains('\\')
    }

    /// Token indexes of the segments, in order.
    fn segments(&self) -> Vec<usize> {
        self.tokens
            .iter()
            .enumerate()
            .filter_map(|(index, token)| matches!(token, Token::Segment(_)).then_some(index))
            .collect()
    }

    fn text(&self, index: usize) -> &'a str {
        match self.tokens[index] {
            Token::Segment(text) | Token::Separator(text) => text,
        }
    }

    fn named(&self, segment: &str, names: &[&str]) -> bool {
        names.iter().any(|name| {
            if self.windows {
                name.eq_ignore_ascii_case(segment)
            } else {
                *name == segment
            }
        })
    }

    /// Segments that may become a wildcard: those strictly between the
    /// application root and the binary (the last segment).
    fn wildcard_candidates(&self) -> Vec<usize> {
        let segments = self.segments();
        let Some((_, directories)) = segments.split_last() else {
            return Vec::new();
        };
        let skip = self.prefix_segments();
        let directories = directories.get(skip..).unwrap_or_default();
        let mut after_user_parent = false;
        let root = directories.iter().position(|&index| {
            let segment = self.text(index);
            let user_name = std::mem::take(&mut after_user_parent);
            after_user_parent = self.named(segment, USER_PARENT_DIRS);
            !user_name && !self.named(segment, GENERIC_DIRS)
        });
        match root {
            Some(root) => directories[root + 1..].to_vec(),
            None => directories.to_vec(),
        }
    }

    /// Leading segments that name a drive or a network share rather than a
    /// directory: `C:`, or the server and share of a UNC path.
    fn prefix_segments(&self) -> usize {
        if !self.windows {
            return 0;
        }
        match self.tokens.first() {
            Some(Token::Separator(lead)) if lead.len() >= 2 => 2,
            Some(Token::Segment(first)) if first.len() == 2 && first.ends_with(':') => 1,
            _ => 0,
        }
    }

    /// The escaped path with version directories wildcarded, unanchored.
    fn body(&self) -> String {
        let candidates = self.wildcard_candidates();
        let mut body = String::new();
        for (index, token) in self.tokens.iter().enumerate() {
            match token {
                Token::Segment(segment)
                    if candidates.contains(&index)
                        && ExclusionPattern::is_version_segment(segment) =>
                {
                    body.push_str(ANY_SEGMENT)
                }
                Token::Segment(text) | Token::Separator(text) => {
                    body.push_str(&ExclusionPattern::escape(text))
                }
            }
        }
        body
    }

    fn anchored(&self, body: String) -> String {
        let flags = if self.windows { "(?i)" } else { "" };
        format!("{flags}^{body}$")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, text: &str) -> bool {
        regex::Regex::new(pattern).expect("pattern").is_match(text)
    }

    #[test]
    fn a_windows_version_directory_below_the_app_root_becomes_a_wildcard() {
        let path = r"C:\Users\x\AppData\Local\Discord\app-1.0.9\Discord.exe";
        let pattern = ExclusionPattern::for_path(path);
        assert_eq!(
            pattern,
            r"(?i)^C:\\Users\\x\\AppData\\Local\\Discord\\[^\\/]+\\Discord\.exe$"
        );
        assert!(matches(&pattern, path));
        assert!(matches(
            &pattern,
            r"c:\users\x\appdata\local\discord\app-1.0.10\discord.exe"
        ));
        assert!(!matches(
            &pattern,
            r"C:\Users\x\AppData\Local\Discord\app-1.0.9\Other.exe"
        ));
        assert!(!matches(
            &pattern,
            r"C:\Users\x\AppData\Local\Discord\a\b\Discord.exe"
        ));
    }

    #[test]
    fn a_linux_version_directory_is_wildcarded_case_sensitively() {
        let pattern = ExclusionPattern::for_path("/opt/app/1.2.3/bin/app");
        assert_eq!(pattern, r"^/opt/app/[^\\/]+/bin/app$");
        assert!(matches(&pattern, "/opt/app/1.2.3/bin/app"));
        assert!(matches(&pattern, "/opt/app/1.2.4/bin/app"));
        assert!(!matches(&pattern, "/OPT/app/1.2.4/bin/app"));
        assert!(!matches(&pattern, "/opt/app/1.2.4/bin/app2"));
        assert!(!matches(&pattern, "/x/opt/app/1.2.4/bin/app"));
    }

    #[test]
    fn a_path_without_a_version_directory_is_only_anchored_and_escaped() {
        assert_eq!(
            ExclusionPattern::for_path("/usr/bin/my-tool.v2"),
            r"^/usr/bin/my\-tool\.v2$"
        );
        let windows = r"C:\Program Files (x86)\Tool+\tool.exe";
        let pattern = ExclusionPattern::for_path(windows);
        assert_eq!(
            pattern,
            r"(?i)^C:\\Program Files \(x86\)\\Tool\+\\tool\.exe$"
        );
        assert!(matches(&pattern, windows));
        assert!(!matches(&pattern, r"C:\Program Files (x86)\Tool\tool.exe"));
    }

    #[test]
    fn the_app_root_itself_is_never_wildcarded() {
        // `1.2-Zip` reads as a version with a tail, but it is the root.
        assert_eq!(
            ExclusionPattern::for_path(r"C:\Program Files\1.2-Zip\7z.exe"),
            r"(?i)^C:\\Program Files\\1\.2\-Zip\\7z\.exe$"
        );
        assert_eq!(
            ExclusionPattern::for_path("/opt/1.2/app"),
            r"^/opt/1\.2/app$"
        );
        assert_eq!(
            ExclusionPattern::for_path("/home/1.0/tool/2.0/tool"),
            r"^/home/1\.0/tool/[^\\/]+/tool$",
            "the user name below home is skipped, not taken as the root"
        );
    }

    #[test]
    fn the_first_non_generic_directory_is_the_root_even_when_it_looks_like_a_version() {
        assert_eq!(
            ExclusionPattern::for_path("/usr/lib/1.2.3/tool"),
            r"^/usr/lib/1\.2\.3/tool$"
        );
        assert_eq!(
            ExclusionPattern::for_path("/usr/lib/1.2.3"),
            r"^/usr/lib/1\.2\.3$",
            "the binary is never wildcarded"
        );
        assert_eq!(
            ExclusionPattern::for_path(r"C:\Windows\System32\svchost.exe"),
            r"(?i)^C:\\Windows\\System32\\svchost\.exe$",
            "no root among generic directories"
        );
        assert_eq!(ExclusionPattern::for_path("tool"), "^tool$");
    }

    #[test]
    fn unc_server_and_share_are_not_the_app_root() {
        assert_eq!(
            ExclusionPattern::for_path(r"\\srv\1.0\App\2.0\app.exe"),
            r"(?i)^\\\\srv\\1\.0\\App\\[^\\/]+\\app\.exe$"
        );
    }

    #[test]
    fn a_service_pattern_anchors_the_program_and_the_service() {
        let path = r"C:\Windows\System32\svchost.exe";
        let pattern = ExclusionPattern::for_service(path, "Dnscache");
        assert_eq!(
            pattern,
            r"(?i)^C:\\Windows\\System32\\svchost\.exe\|Dnscache$"
        );
        assert!(matches(&pattern, &format!("{path}|Dnscache")));
        assert!(!matches(&pattern, &format!("{path}|Wcmsvc")));
        assert!(!matches(&pattern, &format!("{path}|Dnscache, Wcmsvc")));
        assert!(!matches(&pattern, path));

        let unit = ExclusionPattern::for_service("/usr/bin/python3", "backup.service");
        assert_eq!(unit, r"^/usr/bin/python3\|backup\.service$");
        assert!(!matches(&unit, "/usr/bin/python3|other.service"));
    }

    #[test]
    fn version_segments_follow_the_documented_rule() {
        for (segment, expected) in [
            ("app-1.0.9", true),
            ("1.2.3", true),
            ("v2.0", true),
            ("2.0.0-beta", true),
            ("my-app-1.2-rc.1", true),
            ("120.0.6099.71", true),
            ("bin", false),
            ("Discord", false),
            ("lib64", false),
            ("x86", false),
            ("v2", false),
            ("17", false),
            ("1.2.", false),
            ("1.2-", false),
            ("-1.2", false),
            ("python3.11", false),
            ("x86_64-linux-gnu", false),
            ("", false),
        ] {
            assert_eq!(
                ExclusionPattern::is_version_segment(segment),
                expected,
                "{segment:?}"
            );
        }
    }

    #[test]
    fn a_literal_pattern_matches_only_the_exact_text() {
        let pattern = ExclusionPattern::for_literal("arcane-uplink/1.2.3");
        assert_eq!(pattern, r"^arcane\-uplink/1\.2\.3$");
        assert!(matches(&pattern, "arcane-uplink/1.2.3"));
        assert!(!matches(&pattern, "arcane-uplink/1.2.4"));
        assert!(!matches(&pattern, "arcane-uplink/1x2.3"));
        assert!(!matches(&pattern, "ARCANE-UPLINK/1.2.3"));
    }

    #[test]
    fn escaping_matches_the_regex_crate() {
        let text = r"a\b.c+d*e?f(g)h|i[j]k{l}m^n$o#p&q-r~s t/u:v";
        assert_eq!(ExclusionPattern::escape(text), regex::escape(text));
        assert!(matches(
            &format!("^{}$", ExclusionPattern::escape(text)),
            text
        ));
    }
}
