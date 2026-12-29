//! Protected paths: a strict normaliser and the per-OS deny and warn rules.

use super::tables::{self, find};
use super::{OsFlavor, Verdict};
use crate::build_identity::BuildIdentity;

/// Longest path accepted, in bytes (the Windows extended-length limit).
const MAX_PATH_BYTES: usize = 32_767;

/// Why a path was refused before any rule ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathRefusal {
    #[error("the path is empty")]
    Empty,
    #[error("the path is not an absolute local path")]
    NotAbsolute,
    #[error("network and device paths are not accepted")]
    NetworkOrDevice,
    #[error("the path contains a character that is not allowed")]
    InvalidCharacter,
    #[error("the path contains a `..` segment")]
    ParentSegment,
    #[error("the path names an alternate data stream")]
    Stream,
    #[error("the path contains a reserved device name")]
    ReservedName,
    #[error("a path segment ends with a dot or a space")]
    TrailingDotOrSpace,
    #[error("the path contains a short 8.3 name")]
    ShortName,
    #[error("the path is too long")]
    TooLong,
}

impl PathRefusal {
    pub const ALL: [Self; 10] = [
        Self::Empty,
        Self::NotAbsolute,
        Self::NetworkOrDevice,
        Self::InvalidCharacter,
        Self::ParentSegment,
        Self::Stream,
        Self::ReservedName,
        Self::TrailingDotOrSpace,
        Self::ShortName,
        Self::TooLong,
    ];

    /// User-facing wording.
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty | Self::NotAbsolute => "This is not a full local path. Use a path that starts at a drive or at the root folder.",
            Self::NetworkOrDevice => "Network and device paths are not supported. Use a path on a local drive.",
            Self::InvalidCharacter => "The path contains a character that is not allowed.",
            Self::ParentSegment => "Paths that contain \"..\" are not accepted. Use the full path instead.",
            Self::Stream => "Alternate data streams cannot be deleted on their own. Delete the file instead.",
            Self::ReservedName => "The path contains a reserved device name such as CON or NUL.",
            Self::TrailingDotOrSpace => "A name in the path ends with a dot or a space, which Windows does not allow.",
            Self::ShortName => "The path uses a short 8.3 name. Use the full name instead.",
            Self::TooLong => "The path is too long.",
        }
    }
}

/// A path that passed the strict normaliser: absolute, local, no `..`, no
/// device, stream or verbatim forms. Windows paths compare case-insensitively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalPath {
    os: OsFlavor,
    /// Upper-case drive letter on Windows.
    drive: Option<char>,
    segments: Vec<String>,
}

impl NormalPath {
    pub fn parse(path: &str, os: OsFlavor) -> Result<Self, PathRefusal> {
        if path.is_empty() {
            return Err(PathRefusal::Empty);
        }
        if path.len() > MAX_PATH_BYTES {
            return Err(PathRefusal::TooLong);
        }
        if path.chars().any(char::is_control) {
            return Err(PathRefusal::InvalidCharacter);
        }
        match os {
            OsFlavor::Windows => Self::parse_windows(path),
            OsFlavor::Linux => Self::parse_linux(path),
        }
    }

    fn parse_windows(path: &str) -> Result<Self, PathRefusal> {
        let path = path.replace('/', "\\");
        if path.starts_with("\\\\") {
            return Err(PathRefusal::NetworkOrDevice);
        }
        let bytes = path.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || bytes[2] != b'\\'
        {
            return Err(PathRefusal::NotAbsolute);
        }
        let drive = char::from(bytes[0].to_ascii_uppercase());
        let mut segments = Vec::new();
        for segment in path[3..].split('\\') {
            match segment {
                "" | "." => continue,
                ".." => return Err(PathRefusal::ParentSegment),
                _ => {}
            }
            if segment.contains(':') {
                return Err(PathRefusal::Stream);
            }
            if segment
                .chars()
                .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
            {
                return Err(PathRefusal::InvalidCharacter);
            }
            if segment.ends_with('.') || segment.ends_with(' ') {
                return Err(PathRefusal::TrailingDotOrSpace);
            }
            if is_reserved_device_name(segment) {
                return Err(PathRefusal::ReservedName);
            }
            if looks_like_short_name(segment) {
                return Err(PathRefusal::ShortName);
            }
            segments.push(segment.to_string());
        }
        Ok(Self {
            os: OsFlavor::Windows,
            drive: Some(drive),
            segments,
        })
    }

    fn parse_linux(path: &str) -> Result<Self, PathRefusal> {
        if !path.starts_with('/') {
            return Err(PathRefusal::NotAbsolute);
        }
        if path.starts_with("//") {
            return Err(PathRefusal::NetworkOrDevice);
        }
        let mut segments = Vec::new();
        for segment in path.split('/') {
            match segment {
                "" | "." => continue,
                ".." => return Err(PathRefusal::ParentSegment),
                _ => segments.push(segment.to_string()),
            }
        }
        Ok(Self {
            os: OsFlavor::Linux,
            drive: None,
            segments,
        })
    }

    pub fn os(&self) -> OsFlavor {
        self.os
    }

    pub fn drive(&self) -> Option<char> {
        self.drive
    }

    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// The drive root on Windows, `/` on Linux.
    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    pub fn file_name(&self) -> Option<&str> {
        self.segments.last().map(String::as_str)
    }

    pub fn parent(&self) -> Option<Self> {
        let mut parent = self.clone();
        parent.segments.pop()?;
        Some(parent)
    }

    pub fn join(&self, segment: &str) -> Self {
        let mut joined = self.clone();
        joined.segments.push(segment.to_string());
        joined
    }

    /// The canonical display form: `C:\a\b` or `/a/b`.
    pub fn display(&self) -> String {
        match self.drive {
            Some(drive) => format!("{drive}:\\{}", self.segments.join("\\")),
            None => format!("/{}", self.segments.join("/")),
        }
    }

    fn segment_eq(&self, a: &str, b: &str) -> bool {
        if self.os.is_windows() {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    }

    /// The segments below `base`, when this path is `base` or inside it.
    pub fn strip_prefix(&self, base: &NormalPath) -> Option<&[String]> {
        if self.os != base.os
            || self.drive != base.drive
            || base.segments.len() > self.segments.len()
        {
            return None;
        }
        let matches = base
            .segments
            .iter()
            .zip(&self.segments)
            .all(|(a, b)| self.segment_eq(a, b));
        matches.then(|| &self.segments[base.segments.len()..])
    }

    pub fn starts_with(&self, base: &NormalPath) -> bool {
        self.strip_prefix(base).is_some()
    }

    pub fn same_as(&self, other: &NormalPath) -> bool {
        self.strip_prefix(other).is_some_and(<[String]>::is_empty)
    }

    fn segments_match(&self, rest: &[String], pattern: &[&str]) -> bool {
        rest.len() >= pattern.len() && pattern.iter().zip(rest).all(|(p, s)| self.segment_eq(p, s))
    }
}

/// `CON`, `NUL`, `COM1` ... match on the part before the first dot, ignoring
/// trailing spaces, because Windows maps `nul.txt` and `con .log` to devices.
fn is_reserved_device_name(segment: &str) -> bool {
    let base = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    let upper = base.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let rest: String = chars.collect();
    (prefix == "COM" || prefix == "LPT")
        && matches!(
            rest.as_str(),
            "0" | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "\u{b9}"
                | "\u{b2}"
                | "\u{b3}"
        )
}

/// `PROGRA~1` style aliases would let a protected folder be named without its
/// long name, so they are refused rather than resolved.
fn looks_like_short_name(segment: &str) -> bool {
    let (base, ext) = match segment.rfind('.') {
        Some(dot) => (&segment[..dot], &segment[dot + 1..]),
        None => (segment, ""),
    };
    if ext.len() > 3 || base.len() > 8 {
        return false;
    }
    match base.rfind('~') {
        Some(tilde) if tilde >= 1 => {
            let digits = &base[tilde + 1..];
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// Machine-specific roots the path rules need, resolved by the executor (from
/// the registry on Windows, never from caller-controlled environment
/// variables) so [`PathPolicy::check`] stays pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathEnv {
    /// Windows `%SystemRoot%`.
    pub system_root: Option<String>,
    /// Windows `Program Files` and `Program Files (x86)`.
    pub program_dirs: Vec<String>,
    /// Windows `ProgramData`.
    pub program_data: Option<String>,
    /// The folder holding user profiles: `C:\Users` or `/home`.
    pub users_root: Option<String>,
    /// Profile or home roots outside `users_root` (such as `/root`).
    pub profiles: Vec<String>,
    /// The profile of the user the action is performed for; anything in
    /// another profile needs acknowledgement.
    pub current_profile: Option<String>,
    /// The agent's install, data, log and runtime folders.
    pub agent_dirs: Vec<String>,
    /// Linux swap files listed in `/proc/swaps`.
    pub swap_files: Vec<String>,
}

impl PathEnv {
    /// Windows defaults derived from `%SystemRoot%` (such as `C:\Windows`).
    pub fn windows(system_root: &str) -> Self {
        let drive = system_root
            .get(..2)
            .filter(|d| d.ends_with(':'))
            .unwrap_or("C:")
            .to_string();
        Self {
            system_root: Some(system_root.to_string()),
            program_dirs: vec![
                format!("{drive}\\Program Files"),
                format!("{drive}\\Program Files (x86)"),
            ],
            program_data: Some(format!("{drive}\\ProgramData")),
            users_root: Some(format!("{drive}\\Users")),
            profiles: Vec::new(),
            current_profile: None,
            agent_dirs: vec![
                format!("{drive}\\Program Files\\Arcane Uplink"),
                format!("{drive}\\ProgramData\\ArcaneUplink"),
            ],
            swap_files: Vec::new(),
        }
        .with_agent_dirs(vec![format!(
            "{drive}\\ProgramData\\{}",
            BuildIdentity::current().data_folder
        )])
    }

    /// Linux defaults: the packaged agent folders and `/home`.
    pub fn linux() -> Self {
        Self {
            system_root: None,
            program_dirs: Vec::new(),
            program_data: None,
            users_root: Some("/home".to_string()),
            profiles: vec!["/root".to_string()],
            current_profile: None,
            agent_dirs: vec![
                "/var/lib/arcane-uplink".to_string(),
                "/var/log/arcane-uplink".to_string(),
                "/run/arcane-uplink".to_string(),
            ],
            swap_files: Vec::new(),
        }
        .with_agent_dirs(vec![BuildIdentity::current().linux_data_dir.to_string()])
    }

    pub fn for_os(os: OsFlavor) -> Self {
        match os {
            OsFlavor::Windows => Self::windows("C:\\Windows"),
            OsFlavor::Linux => Self::linux(),
        }
    }

    pub fn with_current_profile(mut self, profile: Option<String>) -> Self {
        self.current_profile = profile;
        self
    }

    pub fn with_profiles(mut self, profiles: Vec<String>) -> Self {
        for profile in profiles {
            if !self.profiles.contains(&profile) {
                self.profiles.push(profile);
            }
        }
        self
    }

    pub fn with_agent_dirs(mut self, dirs: Vec<String>) -> Self {
        for dir in dirs {
            if !self.agent_dirs.contains(&dir) {
                self.agent_dirs.push(dir);
            }
        }
        self
    }

    pub fn with_swap_files(mut self, files: Vec<String>) -> Self {
        self.swap_files = files;
        self
    }
}

/// The parsed form of a [`PathEnv`]; entries that do not normalise are dropped.
struct Roots {
    system_root: Option<NormalPath>,
    program_dirs: Vec<NormalPath>,
    program_data: Option<NormalPath>,
    users_roots: Vec<NormalPath>,
    profiles: Vec<NormalPath>,
    current_profile: Option<NormalPath>,
    agent_dirs: Vec<NormalPath>,
    swap_files: Vec<NormalPath>,
    var_lib_denied: Vec<NormalPath>,
}

impl Roots {
    fn resolve(env: &PathEnv, os: OsFlavor) -> Self {
        let one =
            |value: &Option<String>| value.as_deref().and_then(|v| NormalPath::parse(v, os).ok());
        let many = |values: &[String]| {
            values
                .iter()
                .filter_map(|v| NormalPath::parse(v, os).ok())
                .collect::<Vec<_>>()
        };
        let mut users_roots: Vec<NormalPath> = one(&env.users_root).into_iter().collect();
        let mut var_lib_denied = Vec::new();
        if os == OsFlavor::Linux {
            users_roots.extend(NormalPath::parse(tables::LINUX_VAR_HOME, os).ok());
            var_lib_denied.extend(tables::LINUX_VAR_LIB_DENIED.iter().filter_map(|rule| {
                NormalPath::parse(&format!("/var/lib/{}", rule.pattern), os).ok()
            }));
        }
        Self {
            system_root: one(&env.system_root),
            program_dirs: many(&env.program_dirs),
            program_data: one(&env.program_data),
            users_roots,
            profiles: many(&env.profiles),
            current_profile: one(&env.current_profile),
            agent_dirs: many(&env.agent_dirs),
            swap_files: many(&env.swap_files),
            var_lib_denied,
        }
    }

    /// Whether deleting `path` would take a protected root with it.
    fn holds_protected(&self, path: &NormalPath) -> bool {
        self.system_root
            .iter()
            .chain(&self.program_dirs)
            .chain(&self.program_data)
            .chain(&self.users_roots)
            .chain(&self.profiles)
            .chain(&self.current_profile)
            .chain(&self.agent_dirs)
            .chain(&self.swap_files)
            .chain(&self.var_lib_denied)
            .any(|root| root.starts_with(path) && !root.same_as(path))
    }

    fn is_current_profile(&self, profile: &NormalPath) -> bool {
        self.current_profile
            .as_ref()
            .is_some_and(|current| current.same_as(profile))
    }
}

/// Decides whether a path may be deleted.
pub struct PathPolicy;

impl PathPolicy {
    pub fn check(path: &str, env: &PathEnv, os: OsFlavor) -> Verdict {
        match NormalPath::parse(path, os) {
            Ok(path) => Self::check_normal(&path, env),
            Err(refusal) => Verdict::denied(refusal.message()),
        }
    }

    pub fn check_normal(path: &NormalPath, env: &PathEnv) -> Verdict {
        let roots = Roots::resolve(env, path.os());
        let verdict = match path.os() {
            OsFlavor::Windows => Self::check_windows(path, &roots),
            OsFlavor::Linux => Self::check_linux(path, &roots),
        };
        // Applied last so that a more specific refusal keeps its wording.
        if !verdict.is_denied() && roots.holds_protected(path) {
            return Verdict::denied(tables::HOLDS_PROTECTED);
        }
        verdict
    }

    fn check_windows(path: &NormalPath, roots: &Roots) -> Verdict {
        if path.is_root() {
            return Verdict::denied(tables::WIN_DRIVE_ROOT);
        }
        if roots.agent_dirs.iter().any(|dir| path.starts_with(dir)) {
            return Verdict::denied(tables::AGENT_FOLDER);
        }
        if let Some(rule) = find(tables::WIN_VOLUME_ROOT_ENTRIES, &path.segments()[0], true) {
            return Verdict::denied(rule.reason);
        }
        if path
            .segments()
            .iter()
            .any(|segment| segment.eq_ignore_ascii_case(tables::WIN_STORE_APPS_FOLDER))
        {
            return Verdict::denied(tables::WIN_STORE_APPS);
        }
        if let Some(rest) = roots
            .system_root
            .as_ref()
            .and_then(|root| path.strip_prefix(root))
        {
            let allowed = tables::WIN_SYSTEM_ROOT_ALLOWED
                .iter()
                .any(|(pattern, children_only)| {
                    path.segments_match(rest, pattern)
                        && if *children_only {
                            rest.len() > pattern.len()
                        } else {
                            rest.len() == pattern.len()
                        }
                });
            return if allowed {
                Verdict::Allowed
            } else {
                Verdict::denied(tables::WIN_SYSTEM_FOLDER)
            };
        }
        for program_dir in &roots.program_dirs {
            if let Some(rest) = path.strip_prefix(program_dir) {
                return match rest.len() {
                    0 => Verdict::denied(tables::WIN_PROGRAM_ROOT),
                    1 => Verdict::warn(tables::APP_FOLDER_WARNING),
                    _ => Verdict::Allowed,
                };
            }
        }
        if let Some(rest) = roots
            .program_data
            .as_ref()
            .and_then(|dir| path.strip_prefix(dir))
        {
            return match rest.len() {
                0 => Verdict::denied(tables::WIN_PROGRAM_DATA_ROOT),
                1 => Verdict::warn(tables::APP_FOLDER_WARNING),
                _ => Verdict::Allowed,
            };
        }
        Self::check_profiles(path, roots, tables::USERS_ROOT)
    }

    fn check_linux(path: &NormalPath, roots: &Roots) -> Verdict {
        let segments = path.segments();
        let Some(top) = segments.first() else {
            return Verdict::denied(tables::LINUX_ROOT);
        };
        if roots.agent_dirs.iter().any(|dir| path.starts_with(dir)) {
            return Verdict::denied(tables::AGENT_FOLDER);
        }
        if let Some(rule) = find(tables::LINUX_DENIED_SUBTREES, top, false) {
            return Verdict::denied(rule.reason);
        }
        if segments.len() == 1 {
            return Verdict::denied(tables::LINUX_TOP_LEVEL);
        }
        if roots.swap_files.iter().any(|swap| path.same_as(swap)) {
            return Verdict::denied(tables::LINUX_SWAP);
        }
        if let Some((_, reason)) = tables::LINUX_DENIED_FOLDERS.iter().find(|(folder, _)| {
            segments.len() == folder.len() && path.segments_match(segments, folder)
        }) {
            return Verdict::denied(reason);
        }
        if top == "var" && segments[1] == "lib" && segments.len() >= 3 {
            let rest = &segments[2..];
            if let Some(rule) = find(tables::LINUX_VAR_LIB_DENIED, &rest[0], false) {
                let allowed = tables::LINUX_VAR_LIB_ALLOWED_CHILDREN
                    .iter()
                    .any(|pattern| {
                        path.segments_match(rest, pattern) && rest.len() > pattern.len()
                    });
                return if allowed {
                    Verdict::Allowed
                } else {
                    Verdict::denied(rule.reason)
                };
            }
            if rest.len() == 1 {
                return Verdict::warn(tables::LINUX_VAR_LIB_WARNING);
            }
        }
        if top == "opt" && segments.len() == 2 {
            return Verdict::warn(tables::LINUX_OPT_WARNING);
        }
        if top == "srv" {
            return Verdict::warn(tables::LINUX_SRV_WARNING);
        }
        Self::check_profiles(path, roots, tables::LINUX_TOP_LEVEL)
    }

    /// Profile roots are denied; anything in a profile other than the current
    /// user's needs acknowledgement.
    fn check_profiles(path: &NormalPath, roots: &Roots, users_root_reason: &str) -> Verdict {
        let mut profile = None;
        for users_root in &roots.users_roots {
            if let Some(rest) = path.strip_prefix(users_root) {
                if rest.is_empty() {
                    return Verdict::denied(users_root_reason);
                }
                profile = Some(users_root.join(&rest[0]));
                break;
            }
        }
        if profile.is_none() {
            profile = roots.profiles.iter().find(|p| path.starts_with(p)).cloned();
        }
        match profile {
            Some(profile) if path.same_as(&profile) => Verdict::denied(tables::PROFILE_ROOT),
            Some(profile) if !roots.is_current_profile(&profile) => {
                Verdict::warn(tables::OTHER_USER_WARNING)
            }
            _ => Verdict::Allowed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(path: &str) -> Verdict {
        let env =
            PathEnv::windows("C:\\Windows").with_current_profile(Some("C:\\Users\\alice".into()));
        PathPolicy::check(path, &env, OsFlavor::Windows)
    }

    fn linux(path: &str) -> Verdict {
        let env = PathEnv::linux()
            .with_current_profile(Some("/home/alice".into()))
            .with_swap_files(vec!["/swapfile".into(), "/var/swap/file".into()]);
        PathPolicy::check(path, &env, OsFlavor::Linux)
    }

    #[test]
    fn windows_normaliser_refuses_ambiguous_forms() {
        let parse = |p: &str| NormalPath::parse(p, OsFlavor::Windows);
        assert_eq!(
            parse("c:/windows/temp/../system32"),
            Err(PathRefusal::ParentSegment)
        );
        assert_eq!(
            parse("C:\\Users\\bob\\file.txt:stream"),
            Err(PathRefusal::Stream)
        );
        assert_eq!(
            parse("\\\\server\\share\\x"),
            Err(PathRefusal::NetworkOrDevice)
        );
        assert_eq!(parse("\\\\?\\C:\\x"), Err(PathRefusal::NetworkOrDevice));
        assert_eq!(
            parse("\\\\.\\PhysicalDrive0"),
            Err(PathRefusal::NetworkOrDevice)
        );
        assert_eq!(parse("C:\\x\\nul.txt"), Err(PathRefusal::ReservedName));
        assert_eq!(parse("C:\\x\\COM1"), Err(PathRefusal::ReservedName));
        assert_eq!(parse("C:\\x\\name."), Err(PathRefusal::TrailingDotOrSpace));
        assert_eq!(parse("C:\\x\\name "), Err(PathRefusal::TrailingDotOrSpace));
        assert_eq!(parse("C:\\PROGRA~1\\App"), Err(PathRefusal::ShortName));
        assert_eq!(parse("relative\\x"), Err(PathRefusal::NotAbsolute));
        assert_eq!(parse("C:relative"), Err(PathRefusal::NotAbsolute));
        assert_eq!(parse("C:\\a\\b?"), Err(PathRefusal::InvalidCharacter));
        assert_eq!(parse("C:\\a\nb"), Err(PathRefusal::InvalidCharacter));
        let ok = parse("c:/Users//alice/./~$draft.docx").unwrap();
        assert_eq!(ok.display(), "C:\\Users\\alice\\~$draft.docx");
        assert!(parse("C:\\a\\console.log").is_ok());
        assert!(parse("C:\\a\\COM10").is_ok());
    }

    #[test]
    fn linux_normaliser_collapses_and_refuses() {
        let parse = |p: &str| NormalPath::parse(p, OsFlavor::Linux);
        assert_eq!(parse("/a//b/./c").unwrap().display(), "/a/b/c");
        assert_eq!(parse("/a/../b"), Err(PathRefusal::ParentSegment));
        assert_eq!(parse("a/b"), Err(PathRefusal::NotAbsolute));
        assert_eq!(parse("//host/x"), Err(PathRefusal::NetworkOrDevice));
        assert!(parse("/home/a/C:\\odd name").is_ok());
    }

    #[test]
    fn windows_system_folders() {
        assert!(win("C:\\").is_denied());
        assert!(win("D:/").is_denied());
        assert!(win("C:\\Windows\\System32\\drivers\\etc\\hosts").is_denied());
        assert!(win("c:\\windows").is_denied());
        assert!(win("C:\\Windows\\Temp").is_denied());
        assert_eq!(win("C:\\Windows\\Temp\\x.tmp"), Verdict::Allowed);
        assert_eq!(
            win("C:\\Windows\\SoftwareDistribution\\Download\\abc"),
            Verdict::Allowed
        );
        assert!(win("C:\\Windows\\SoftwareDistribution\\Download").is_denied());
        assert!(win("C:\\Windows\\SoftwareDistribution\\DataStore\\x").is_denied());
        assert_eq!(win("C:\\Windows\\Minidump\\1.dmp"), Verdict::Allowed);
        assert_eq!(win("C:\\Windows\\MEMORY.DMP"), Verdict::Allowed);
        assert_eq!(
            win("C:\\Windows\\LiveKernelReports\\WATCHDOG"),
            Verdict::Allowed
        );
        assert!(win("C:\\Windows\\temp\\..\\System32").is_denied());
    }

    #[test]
    fn windows_volume_entries_and_store_apps() {
        for path in [
            "C:\\System Volume Information",
            "D:\\System Volume Information\\x",
            "C:\\$Recycle.Bin\\S-1-5-21",
            "C:\\Recovery",
            "C:\\$WinREAgent\\Scratch",
            "C:\\Boot\\BCD",
            "C:\\EFI",
            "C:\\Config.Msi\\x.rbf",
        ] {
            assert!(win(path).is_denied(), "{path}");
        }
        let pagefile = win("C:\\pagefile.sys");
        assert!(pagefile.reason().unwrap().contains("virtual memory"));
        assert!(win("C:\\hiberfil.sys")
            .reason()
            .unwrap()
            .contains("hibernation"));
        assert!(win("C:\\swapfile.sys").is_denied());
        assert_eq!(win("C:\\Data\\pagefile.sys"), Verdict::Allowed);
        let store = win("C:\\Program Files\\WindowsApps\\Some.App_1.0");
        assert!(store.reason().unwrap().contains("Uninstall the app"));
        assert!(win("C:\\Users\\alice\\AppData\\Local\\Microsoft\\WindowsApps\\x.exe").is_denied());
    }

    #[test]
    fn windows_program_and_profile_folders() {
        assert!(win("C:\\Program Files").is_denied());
        assert!(win("C:\\Program Files (x86)").is_denied());
        assert!(win("C:\\ProgramData").is_denied());
        assert!(win("C:\\Program Files\\App").needs_acknowledgement());
        assert!(win("C:\\ProgramData\\Vendor").needs_acknowledgement());
        assert_eq!(win("C:\\Program Files\\App\\cache\\x"), Verdict::Allowed);
        assert!(win("C:\\Users").is_denied());
        assert!(win("C:\\Users\\alice").is_denied());
        assert!(win("C:\\Users\\Public").is_denied());
        assert_eq!(win("C:\\Users\\alice\\Downloads\\x"), Verdict::Allowed);
        assert_eq!(win("C:\\users\\ALICE\\Downloads\\x"), Verdict::Allowed);
        assert!(win("C:\\Users\\bob\\Downloads\\x").needs_acknowledgement());
        assert!(win("C:\\Program Files\\Arcane Uplink\\uplink-agent.exe").is_denied());
        assert!(win("C:\\ProgramData\\ArcaneUplink\\logs").is_denied());
        let own = BuildIdentity::current().data_folder;
        assert!(win(&format!("C:\\ProgramData\\{own}\\logs")).is_denied());
        assert_eq!(win("D:\\Games\\old"), Verdict::Allowed);
    }

    #[test]
    fn windows_without_a_current_profile_warns_for_every_profile() {
        let env = PathEnv::windows("C:\\Windows");
        let verdict = PathPolicy::check("C:\\Users\\alice\\x", &env, OsFlavor::Windows);
        assert!(verdict.needs_acknowledgement());
    }

    #[test]
    fn windows_system_root_on_another_drive() {
        let env = PathEnv::windows("D:\\WINNT");
        assert!(PathPolicy::check("D:\\WINNT\\System32\\x", &env, OsFlavor::Windows).is_denied());
        assert!(PathPolicy::check("D:\\Program Files", &env, OsFlavor::Windows).is_denied());
        assert_eq!(
            PathPolicy::check("C:\\Windows\\x", &env, OsFlavor::Windows),
            Verdict::Allowed
        );
    }

    #[test]
    fn linux_system_folders() {
        assert!(linux("/").is_denied());
        assert!(linux("/usr/lib/x").is_denied());
        assert!(linux("/etc/hosts").is_denied());
        assert!(linux("/proc/1").is_denied());
        assert!(linux("/boot/vmlinuz").is_denied());
        assert!(linux("/var").is_denied());
        assert!(linux("/data").is_denied());
        assert!(linux("/home").is_denied());
        assert!(linux("/root").is_denied());
        assert_eq!(linux("/var/cache/apt/archives/x.deb"), Verdict::Allowed);
        assert!(linux("/var/lib/dpkg/status").is_denied());
        assert!(linux("/var/lib/systemd/timers").is_denied());
        assert_eq!(linux("/var/lib/systemd/coredump/core.x"), Verdict::Allowed);
        assert!(linux("/var/lib/systemd/coredump").is_denied());
        let docker = linux("/var/lib/docker/overlay2");
        assert!(docker.is_denied() && docker.reason().unwrap().contains("docker system prune"));
        assert!(linux("/var/lib/containers")
            .reason()
            .unwrap()
            .contains("podman system prune"));
        assert!(linux("/swapfile").is_denied());
        assert!(linux("/var/swap/file")
            .reason()
            .unwrap()
            .contains("swapoff"));
        assert!(linux("/var/lib/arcane-uplink/state.db").is_denied());
        assert!(linux("/run/arcane-uplink").is_denied());
    }

    #[test]
    fn linux_warnings_and_homes() {
        assert!(linux("/home/alice").is_denied());
        assert_eq!(linux("/home/alice/Downloads/x"), Verdict::Allowed);
        assert!(linux("/home/bob/Downloads/x").needs_acknowledgement());
        assert!(linux("/root/.cache").needs_acknowledgement());
        assert!(linux("/opt/app").needs_acknowledgement());
        assert_eq!(linux("/opt/app/cache/x"), Verdict::Allowed);
        assert!(linux("/srv/www/site").needs_acknowledgement());
        assert!(linux("/var/lib/mysql").needs_acknowledgement());
        assert_eq!(linux("/var/lib/mysql/old.log"), Verdict::Allowed);
        assert_eq!(linux("/data/scratch"), Verdict::Allowed);
        assert!(linux("/var/log/arcane-uplink/agent.log").is_denied());
    }

    #[test]
    fn linux_folders_that_hold_protected_data_are_denied() {
        for path in [
            "/var",
            "/var/lib",
            "/var/log",
            "/var/home",
            "/var/home/alice",
            "/var/roothome",
            "/var/swap",
            "/nix",
            "/nix/store",
            "/nix/store/abc-pkg",
            "/ostree",
            "/ostree/repo",
            "/sysroot/ostree/repo",
        ] {
            assert!(linux(path).is_denied(), "{path}");
        }
        assert!(linux("/var/lib/mysql").needs_acknowledgement());
        assert_eq!(linux("/var/log/nginx"), Verdict::Allowed);
        assert_eq!(
            linux("/var/home/alice/x"),
            Verdict::warn(tables::OTHER_USER_WARNING)
        );
        assert_eq!(linux("/var/library"), Verdict::Allowed);
        assert_eq!(linux("/var/Log"), Verdict::Allowed);
        assert_eq!(linux("/var/swa"), Verdict::Allowed);
    }

    /// Every root moved below ordinary folders, so only the ancestor rule can
    /// refuse them.
    fn moved_windows_env() -> PathEnv {
        PathEnv {
            system_root: Some(r"D:\os\a\Windows".into()),
            program_dirs: vec![r"D:\apps\a\Program Files".into()],
            program_data: Some(r"D:\shared\a\ProgramData".into()),
            users_root: Some(r"D:\people\a\Users".into()),
            profiles: vec![r"D:\services\a\profile".into()],
            current_profile: Some(r"E:\me\a\alice".into()),
            agent_dirs: vec![r"D:\agent\a\ArcaneUplink".into()],
            swap_files: vec![r"D:\memory\a\swap.bin".into()],
        }
    }

    #[test]
    fn windows_folders_that_hold_protected_roots_are_denied() {
        let env = moved_windows_env();
        let check = |path: &str| PathPolicy::check(path, &env, OsFlavor::Windows);
        for path in [
            r"D:\os",
            r"d:\OS\A",
            r"D:\apps\a",
            r"D:\shared",
            r"D:\people\a",
            r"D:\services\a",
            r"E:\me",
            r"D:\agent",
            r"D:\memory\a",
        ] {
            assert!(check(path).is_denied(), "{path}");
        }
        assert_eq!(check(r"D:\os\b"), Verdict::Allowed);
        assert_eq!(check(r"D:\peop"), Verdict::Allowed);
        assert_eq!(check(r"F:\people"), Verdict::Allowed);
        for path in [r"C:\", r"C:\Program Files", r"C:\ProgramData", r"C:\Users"] {
            assert!(win(path).is_denied(), "{path}");
        }
    }

    #[test]
    fn every_ancestor_of_every_protected_root_is_denied() {
        let linux_env = PathEnv::linux()
            .with_current_profile(Some("/data/people/alice".into()))
            .with_profiles(vec!["/srv/accounts/build".into()])
            .with_agent_dirs(vec!["/opt/vendor/uplink/data".into()])
            .with_swap_files(vec!["/var/cache/swap/file".into()]);
        let windows_env =
            PathEnv::windows(r"C:\Windows").with_current_profile(Some(r"C:\Users\alice".into()));
        for (env, os) in [
            (linux_env, OsFlavor::Linux),
            (windows_env, OsFlavor::Windows),
            (moved_windows_env(), OsFlavor::Windows),
        ] {
            let roots = Roots::resolve(&env, os);
            let all: Vec<&NormalPath> = roots
                .system_root
                .iter()
                .chain(&roots.program_dirs)
                .chain(&roots.program_data)
                .chain(&roots.users_roots)
                .chain(&roots.profiles)
                .chain(&roots.current_profile)
                .chain(&roots.agent_dirs)
                .chain(&roots.swap_files)
                .chain(&roots.var_lib_denied)
                .collect();
            assert!(!all.is_empty());
            for root in all {
                let mut ancestor = root.parent();
                while let Some(path) = ancestor {
                    let verdict = PathPolicy::check_normal(&path, &env);
                    assert!(
                        verdict.is_denied(),
                        "{} above {}",
                        path.display(),
                        root.display()
                    );
                    ancestor = path.parent();
                }
            }
        }
    }

    #[test]
    fn refusals_are_denied_with_their_message() {
        let verdict = win("\\\\server\\share\\x");
        assert_eq!(
            verdict,
            Verdict::denied(PathRefusal::NetworkOrDevice.message())
        );
    }
}
