//! Opens an installed app's own removal path: its uninstaller or Settings page on Windows, the
//! right removal command for its package format on Linux. Nothing here removes anything itself,
//! and nothing runs with more rights than the app has: uninstallers ask for administrator
//! approval themselves, as they do when started from Settings.

use uplink_core::entity_policy::{NormalPath, OsFlavor};
use uplink_core::DisplayPath;
use uplink_proto::installs::{InstallScope, PackageRecord, PackageSourceKind};

pub const NOT_FOUND: &str = "The uninstaller listed for this app was not found";
pub const NOT_LOCAL: &str = "The uninstaller listed for this app is not a program on this computer";
pub const OS_MANAGED: &str = "Windows manages this component";
pub const OTHER_USER: &str = "This app was installed for another user, who has to uninstall it";
pub const OWNER_UNKNOWN: &str = "Could not confirm which user this app was installed for";
pub const NO_COMMAND: &str = "No removal command is known for this kind of package";
pub const DESKTOP_ENTRY_NOTE: &str = "Also remove its desktop entry if you created one";

/// Facts the pure builders need from the machine.
pub trait UninstallEnv {
    fn windows(&self) -> bool;
    fn file_exists(&self, path: &str) -> bool;
    /// The Windows folder from the machine registry, never from the environment.
    fn system_root(&self) -> Option<String>;
    /// The SID of the user the app runs as.
    fn current_user_sid(&self) -> Option<String>;
}

/// This machine.
pub struct SystemEnv;

impl UninstallEnv for SystemEnv {
    fn windows(&self) -> bool {
        cfg!(windows)
    }

    fn file_exists(&self, path: &str) -> bool {
        std::path::Path::new(path).is_file()
    }

    fn system_root(&self) -> Option<String> {
        #[cfg(windows)]
        {
            crate::platform::elevated_request::windows_dir()
                .ok()
                .map(|dir| dir.to_string_lossy().into_owned())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    fn current_user_sid(&self) -> Option<String> {
        #[cfg(windows)]
        {
            crate::platform::elevation::Elevation::current_user_sid().ok()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

/// A program to start, with its arguments as one command-line string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallCommand {
    pub program: String,
    pub arguments: String,
}

/// A page of the Windows Settings app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsTarget {
    /// Installed apps.
    InstalledApps,
    /// One packaged app's own page, by package family name.
    PackagedApp { family_name: String },
}

impl SettingsTarget {
    pub const INSTALLED_APPS: &'static str = "ms-settings:appsfeatures";

    pub fn uri(&self) -> String {
        match self {
            Self::InstalledApps => Self::INSTALLED_APPS.to_owned(),
            Self::PackagedApp { family_name } => {
                format!("ms-settings:appsfeatures-app?{family_name}")
            }
        }
    }
}

/// What "Uninstall..." does for one app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UninstallEntry {
    Run(UninstallCommand),
    OpenSettings(SettingsTarget),
    /// Commands to run in a terminal; `note` is empty when there is nothing to add.
    ShowCommand {
        commands: Vec<String>,
        note: String,
    },
    NotAvailable {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UninstallError {
    #[error("{0}")]
    NotAvailable(String),
    #[error("Could not open it. {0}")]
    Launch(String),
}

impl UninstallEntry {
    pub fn for_record(record: &PackageRecord) -> Self {
        Self::for_record_in(record, &SystemEnv)
    }

    /// [`Self::for_record`] against injected machine facts.
    pub fn for_record_in(record: &PackageRecord, env: &dyn UninstallEnv) -> Self {
        if !env.windows() {
            return Self::for_linux(record);
        }
        let entry = Self::for_windows(record, env);
        match (&entry, Self::run_refusal(&record.scope, env)) {
            (Self::Run(_), Some(reason)) => Self::not_available(reason),
            _ => entry,
        }
    }

    /// Why the viewer must not start this record's uninstaller: any user can write their own
    /// uninstall entry, and it would run as the viewer. `current` marks the app's own hive.
    fn run_refusal(scope: &InstallScope, env: &dyn UninstallEnv) -> Option<&'static str> {
        let InstallScope::User { user } = scope else {
            return None;
        };
        match env.current_user_sid() {
            Some(sid) if !user.is_empty() => {
                let own = user == "current" || user.eq_ignore_ascii_case(&sid);
                (!own).then_some(OTHER_USER)
            }
            _ => Some(OWNER_UNKNOWN),
        }
    }

    fn not_available(reason: &str) -> Self {
        Self::NotAvailable {
            reason: reason.to_owned(),
        }
    }

    fn for_windows(record: &PackageRecord, env: &dyn UninstallEnv) -> Self {
        if record.source == PackageSourceKind::Msix {
            if record.hidden {
                return Self::not_available(OS_MANAGED);
            }
            return Self::OpenSettings(match record.extra.get("msix_family_name") {
                Some(family) if !family.is_empty() => SettingsTarget::PackagedApp {
                    family_name: family.clone(),
                },
                _ => SettingsTarget::InstalledApps,
            });
        }
        match record.extra.get("uninstall_string") {
            Some(raw) if !raw.trim().is_empty() => match UninstallCommand::parse(raw, env) {
                Ok(command) => Self::Run(command),
                Err(reason) => Self::NotAvailable { reason },
            },
            _ => Self::OpenSettings(SettingsTarget::InstalledApps),
        }
    }

    fn for_linux(record: &PackageRecord) -> Self {
        let user = matches!(record.scope, InstallScope::User { .. });
        match RemoveCommand::for_source(
            &record.source,
            &record.name,
            user,
            record.install_location.as_deref(),
        ) {
            Some(remove) => Self::ShowCommand {
                commands: remove.commands,
                note: remove.note.unwrap_or_default(),
            },
            None => Self::not_available(NO_COMMAND),
        }
    }

    /// Starts the uninstaller or opens the Settings page. Blocking; call it from a blocking task.
    pub fn launch(&self) -> Result<(), UninstallError> {
        match self {
            Self::Run(command) => shell_open(&command.program, &command.arguments),
            Self::OpenSettings(target) => shell_open(&target.uri(), ""),
            Self::ShowCommand { .. } => Err(UninstallError::NotAvailable(
                "Run the command in a terminal".into(),
            )),
            Self::NotAvailable { reason } => Err(UninstallError::NotAvailable(reason.clone())),
        }
    }
}

impl UninstallCommand {
    /// Reads a registry `UninstallString` the way Windows starts it, refusing anything that is
    /// not an existing local `.exe`.
    pub fn parse(raw: &str, env: &dyn UninstallEnv) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.to_ascii_lowercase().starts_with("msiexec") {
            return Self::parse_msiexec(raw, env);
        }
        if let Some(rest) = raw.strip_prefix('"') {
            let (program, arguments) = rest.split_once('"').ok_or_else(|| NOT_FOUND.to_owned())?;
            let program = Self::validate_program(program, env)?;
            return Ok(Self {
                program,
                arguments: arguments.trim_start().to_owned(),
            });
        }
        Self::parse_unquoted(raw, env)
    }

    /// The longest prefix that ends in `.exe` and exists is the program; the rest are arguments.
    fn parse_unquoted(raw: &str, env: &dyn UninstallEnv) -> Result<Self, String> {
        let lower = raw.to_ascii_lowercase();
        let mut ends: Vec<usize> = lower
            .match_indices(".exe")
            .map(|(index, _)| index + 4)
            .filter(|end| raw[*end..].is_empty() || raw[*end..].starts_with(char::is_whitespace))
            .collect();
        ends.sort_unstable_by(|a, b| b.cmp(a));
        let mut refusal = None;
        for end in ends {
            match Self::validate_program(&raw[..end], env) {
                Ok(program) => {
                    return Ok(Self {
                        program,
                        arguments: raw[end..].trim_start().to_owned(),
                    });
                }
                Err(reason) if refusal.is_none() || reason == NOT_LOCAL => refusal = Some(reason),
                Err(_) => {}
            }
        }
        Err(refusal.unwrap_or_else(|| NOT_FOUND.to_owned()))
    }

    fn parse_msiexec(raw: &str, env: &dyn UninstallEnv) -> Result<Self, String> {
        let after_name = raw
            .get(7..)
            .map(|rest| {
                let lower = rest.to_ascii_lowercase();
                lower.strip_prefix(".exe").map_or(rest, |_| &rest[4..])
            })
            .unwrap_or_default();
        let arguments = after_name.trim_start();
        let mut chars = arguments.chars();
        let valid_switch =
            chars.next() == Some('/') && matches!(chars.next(), Some('i' | 'I' | 'x' | 'X'));
        let guid = arguments.get(2..).map(str::trim_start).unwrap_or_default();
        if !after_name.starts_with(char::is_whitespace)
            || !valid_switch
            || !is_guid(guid.trim_end())
        {
            return Err(NOT_FOUND.to_owned());
        }
        let root = env.system_root().ok_or_else(|| NOT_FOUND.to_owned())?;
        let program = format!(r"{}\System32\msiexec.exe", root.trim_end_matches('\\'));
        Ok(Self {
            program,
            arguments: format!("/x {}", guid.trim_end()),
        })
    }

    fn validate_program(program: &str, env: &dyn UninstallEnv) -> Result<String, String> {
        if !program.to_ascii_lowercase().ends_with(".exe") {
            return Err(NOT_FOUND.to_owned());
        }
        let normal = NormalPath::parse(&DisplayPath::normalise(program), OsFlavor::Windows)
            .map_err(|_| NOT_LOCAL.to_owned())?;
        let path = normal.display();
        if env.file_exists(&path) {
            Ok(path)
        } else {
            Err(NOT_FOUND.to_owned())
        }
    }
}

/// `{8-4-4-4-12}` hexadecimal.
fn is_guid(text: &str) -> bool {
    let Some(inner) = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')) else {
        return false;
    };
    let parts: Vec<&str> = inner.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(len, part)| part.len() == *len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The commands that remove a package on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveCommand {
    pub commands: Vec<String>,
    pub note: Option<String>,
}

impl RemoveCommand {
    /// The removal command for `name` installed by `source`; `user` marks a per-user install.
    pub fn for_source(
        source: &PackageSourceKind,
        name: &str,
        user: bool,
        install_location: Option<&str>,
    ) -> Option<Self> {
        let quoted = shell_quote(name);
        let command = match source {
            PackageSourceKind::Dpkg => format!("sudo apt remove {quoted}"),
            PackageSourceKind::Dnf => format!("sudo dnf remove {quoted}"),
            PackageSourceKind::Zypper => format!("sudo zypper remove {quoted}"),
            PackageSourceKind::Pacman => format!("sudo pacman -R {quoted}"),
            PackageSourceKind::Snap => format!("sudo snap remove {quoted}"),
            PackageSourceKind::RpmOstree => format!("rpm-ostree uninstall {quoted}"),
            PackageSourceKind::PackageKit => format!("pkcon remove {quoted}"),
            PackageSourceKind::Flatpak if user => format!("flatpak uninstall --user {quoted}"),
            PackageSourceKind::Flatpak => format!("flatpak uninstall {quoted}"),
            PackageSourceKind::AppImage => {
                let file = install_location.filter(|file| !file.is_empty())?;
                return Some(Self {
                    commands: vec![format!("rm {}", shell_quote(file))],
                    note: Some(DESKTOP_ENTRY_NOTE.to_owned()),
                });
            }
            _ => return None,
        };
        Some(Self {
            commands: vec![command],
            note: None,
        })
    }
}

/// Quotes a word for a POSIX shell: plain words stay as they are, anything else goes in single
/// quotes with embedded quotes closed, escaped and reopened.
pub fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-:@%/=,".contains(&b));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(windows)]
fn shell_open(file: &str, parameters: &str) -> Result<(), UninstallError> {
    use widestring::U16CString;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use crate::platform::elevation::ComApartment;

    let wide = |text: &str| {
        U16CString::from_str(text).map_err(|error| UninstallError::Launch(error.to_string()))
    };
    let _com = ComApartment::enter();
    let verb = wide("open")?;
    let file = wide(file)?;
    let parameters = wide(parameters)?;
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if parameters.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(parameters.as_ptr())
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the wide strings it points to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| UninstallError::Launch(error.message()))
}

#[cfg(not(windows))]
fn shell_open(_file: &str, _parameters: &str) -> Result<(), UninstallError> {
    Err(UninstallError::NotAvailable(
        "Opening an uninstaller is only available on Windows".into(),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use uplink_proto::installs::PackageKey;

    use super::*;

    struct FakeEnv {
        windows: bool,
        files: HashSet<String>,
        root: Option<String>,
        sid: Option<String>,
    }

    const OWN_SID: &str = "S-1-5-21-1-2-3-1001";
    const OTHER_SID: &str = "S-1-5-21-1-2-3-1002";

    impl FakeEnv {
        fn windows(files: &[&str]) -> Self {
            Self {
                windows: true,
                files: files.iter().map(|f| (*f).to_owned()).collect(),
                root: Some(r"C:\Windows".into()),
                sid: Some(OWN_SID.into()),
            }
        }
    }

    impl UninstallEnv for FakeEnv {
        fn windows(&self) -> bool {
            self.windows
        }

        fn file_exists(&self, path: &str) -> bool {
            self.files.contains(path)
        }

        fn system_root(&self) -> Option<String> {
            self.root.clone()
        }

        fn current_user_sid(&self) -> Option<String> {
            self.sid.clone()
        }
    }

    fn record(source: PackageSourceKind, name: &str) -> PackageRecord {
        PackageRecord::new(PackageKey::source_name(&source, name), name, source)
    }

    fn with_string(raw: &str) -> PackageRecord {
        let mut record = record(PackageSourceKind::WindowsRegistry, "App");
        record.extra.insert("uninstall_string".into(), raw.into());
        record
    }

    fn run(entry: UninstallEntry) -> UninstallCommand {
        match entry {
            UninstallEntry::Run(command) => command,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn fixtures_from_real_uninstall_strings_split_into_program_and_arguments() {
        let env = FakeEnv::windows(&[
            r"C:\Program Files\Mozilla Firefox\uninstall\helper.exe",
            r"C:\Program Files (x86)\App\unins000.exe",
            r"C:\Users\a\AppData\Local\Programs\x\Uninstall x.exe",
        ]);
        let cases = [
            (
                r#""C:\Program Files\Mozilla Firefox\uninstall\helper.exe""#,
                r"C:\Program Files\Mozilla Firefox\uninstall\helper.exe",
                "",
            ),
            (
                r"C:\Program Files (x86)\App\unins000.exe /SILENT",
                r"C:\Program Files (x86)\App\unins000.exe",
                "/SILENT",
            ),
            (
                r#""C:\Users\a\AppData\Local\Programs\x\Uninstall x.exe" /currentuser"#,
                r"C:\Users\a\AppData\Local\Programs\x\Uninstall x.exe",
                "/currentuser",
            ),
        ];
        for (raw, program, arguments) in cases {
            let command = run(UninstallEntry::for_record_in(&with_string(raw), &env));
            assert_eq!(command.program, program, "{raw}");
            assert_eq!(command.arguments, arguments, "{raw}");
        }
    }

    #[test]
    fn an_unquoted_path_with_spaces_picks_the_longest_existing_prefix() {
        let env = FakeEnv::windows(&[r"C:\Program Files\App\uninst.exe"]);
        let command = run(UninstallEntry::for_record_in(
            &with_string(r"C:\Program Files\App\uninst.exe /S"),
            &env,
        ));
        assert_eq!(command.program, r"C:\Program Files\App\uninst.exe");
        assert_eq!(command.arguments, "/S");
        let missing = FakeEnv::windows(&[]);
        assert_eq!(
            UninstallEntry::for_record_in(&with_string(r"C:\x\a.exe /S"), &missing),
            UninstallEntry::NotAvailable {
                reason: NOT_FOUND.into()
            }
        );
    }

    #[test]
    fn msiexec_becomes_a_system_msiexec_removal_with_a_validated_guid() {
        let env = FakeEnv::windows(&[]);
        let guid = "{12345678-ABCD-4321-abcd-0123456789AB}";
        for raw in [
            format!("MsiExec.exe /X{guid}"),
            format!("msiexec /I{guid}"),
            format!("MSIEXEC.EXE /i {guid}"),
        ] {
            let command = run(UninstallEntry::for_record_in(&with_string(&raw), &env));
            assert_eq!(command.program, r"C:\Windows\System32\msiexec.exe", "{raw}");
            assert_eq!(command.arguments, format!("/x {guid}"), "{raw}");
        }
        for bad in [
            "MsiExec.exe /X{1234}",
            "MsiExec.exe /X{12345678-ABCD-4321-abcd-0123456789ZZ}",
            "MsiExec.exe /Q{12345678-ABCD-4321-abcd-0123456789AB}",
            "msiexec.exe.evil /X{12345678-ABCD-4321-abcd-0123456789AB}",
        ] {
            assert!(
                matches!(
                    UninstallEntry::for_record_in(&with_string(bad), &env),
                    UninstallEntry::NotAvailable { .. }
                ),
                "{bad}"
            );
        }
        let mut no_root = FakeEnv::windows(&[]);
        no_root.root = None;
        assert!(matches!(
            UninstallEntry::for_record_in(&with_string(&format!("msiexec /x{guid}")), &no_root),
            UninstallEntry::NotAvailable { .. }
        ));
    }

    #[test]
    fn relative_unc_and_non_exe_programs_are_refused() {
        let env = FakeEnv::windows(&[r"C:\a\b.exe", r"C:\a\b.bat"]);
        for raw in [
            r#""uninstall.exe" /S"#,
            r#""\\server\share\unins.exe" /S"#,
            r"\\server\share\unins.exe /S",
            r#""C:\a\b.bat""#,
            r#""C:\a\b.exe"#,
        ] {
            assert!(
                matches!(
                    UninstallEntry::for_record_in(&with_string(raw), &env),
                    UninstallEntry::NotAvailable { .. }
                ),
                "{raw}"
            );
        }
        let UninstallEntry::NotAvailable { reason } =
            UninstallEntry::for_record_in(&with_string(r#""\\server\share\unins.exe""#), &env)
        else {
            panic!("refused");
        };
        assert_eq!(reason, NOT_LOCAL);
    }

    fn owned_by(user: &str) -> PackageRecord {
        let mut record = with_string(r"C:\x\unins.exe");
        record.scope = InstallScope::User { user: user.into() };
        record
    }

    #[test]
    fn only_system_and_own_records_run_their_uninstaller() {
        let env = FakeEnv::windows(&[r"C:\x\unins.exe"]);
        for record in [
            with_string(r"C:\x\unins.exe"),
            owned_by(OWN_SID),
            owned_by(&OWN_SID.to_ascii_lowercase()),
            owned_by("current"),
        ] {
            run(UninstallEntry::for_record_in(&record, &env));
        }
        for (user, reason) in [(OTHER_SID, OTHER_USER), ("", OWNER_UNKNOWN)] {
            assert_eq!(
                UninstallEntry::for_record_in(&owned_by(user), &env),
                UninstallEntry::NotAvailable {
                    reason: reason.into()
                }
            );
        }
    }

    #[test]
    fn an_unknown_viewer_runs_no_per_user_uninstaller() {
        let mut env = FakeEnv::windows(&[r"C:\x\unins.exe"]);
        env.sid = None;
        for user in [OWN_SID, "current"] {
            assert_eq!(
                UninstallEntry::for_record_in(&owned_by(user), &env),
                UninstallEntry::NotAvailable {
                    reason: OWNER_UNKNOWN.into()
                }
            );
        }
        run(UninstallEntry::for_record_in(
            &with_string(r"C:\x\unins.exe"),
            &env,
        ));
    }

    #[test]
    fn a_registry_app_without_an_uninstall_string_opens_installed_apps() {
        let env = FakeEnv::windows(&[]);
        assert_eq!(
            UninstallEntry::for_record_in(&record(PackageSourceKind::WindowsRegistry, "x"), &env),
            UninstallEntry::OpenSettings(SettingsTarget::InstalledApps)
        );
        assert_eq!(
            SettingsTarget::InstalledApps.uri(),
            "ms-settings:appsfeatures"
        );
    }

    #[test]
    fn msix_apps_open_their_page_and_framework_packages_are_not_available() {
        let env = FakeEnv::windows(&[]);
        let mut app = record(PackageSourceKind::Msix, "Microsoft.Todos_8wekyb3d8bbwe");
        app.extra.insert(
            "msix_family_name".into(),
            "Microsoft.Todos_8wekyb3d8bbwe".into(),
        );
        assert_eq!(
            UninstallEntry::for_record_in(&app, &env),
            UninstallEntry::OpenSettings(SettingsTarget::PackagedApp {
                family_name: "Microsoft.Todos_8wekyb3d8bbwe".into()
            })
        );
        app.hidden = true;
        assert_eq!(
            UninstallEntry::for_record_in(&app, &env),
            UninstallEntry::NotAvailable {
                reason: OS_MANAGED.into()
            }
        );
    }

    fn linux() -> FakeEnv {
        FakeEnv {
            windows: false,
            files: HashSet::new(),
            root: None,
            sid: None,
        }
    }

    #[test]
    fn linux_builds_the_command_of_each_package_format() {
        let cases = [
            (PackageSourceKind::Dpkg, "sudo apt remove vim"),
            (PackageSourceKind::Dnf, "sudo dnf remove vim"),
            (PackageSourceKind::Zypper, "sudo zypper remove vim"),
            (PackageSourceKind::Pacman, "sudo pacman -R vim"),
            (PackageSourceKind::Snap, "sudo snap remove vim"),
            (PackageSourceKind::Flatpak, "flatpak uninstall vim"),
        ];
        for (source, expected) in cases {
            assert_eq!(
                UninstallEntry::for_record_in(&record(source, "vim"), &linux()),
                UninstallEntry::ShowCommand {
                    commands: vec![expected.into()],
                    note: String::new()
                }
            );
        }
    }

    #[test]
    fn flatpak_user_installs_add_user_and_appimages_remove_the_file() {
        let mut flatpak = record(PackageSourceKind::Flatpak, "org.example.App");
        flatpak.scope = InstallScope::User {
            user: "current".into(),
        };
        let UninstallEntry::ShowCommand { commands, .. } =
            UninstallEntry::for_record_in(&flatpak, &linux())
        else {
            panic!("command");
        };
        assert_eq!(commands, ["flatpak uninstall --user org.example.App"]);
        let mut image = record(PackageSourceKind::AppImage, "tool");
        image.install_location = Some("/home/me/Apps/My Tool.AppImage".into());
        assert_eq!(
            UninstallEntry::for_record_in(&image, &linux()),
            UninstallEntry::ShowCommand {
                commands: vec!["rm '/home/me/Apps/My Tool.AppImage'".into()],
                note: DESKTOP_ENTRY_NOTE.into()
            }
        );
        image.install_location = None;
        assert!(matches!(
            UninstallEntry::for_record_in(&image, &linux()),
            UninstallEntry::NotAvailable { .. }
        ));
    }

    #[test]
    fn names_with_quotes_or_spaces_are_quoted_safely() {
        assert_eq!(shell_quote("vim"), "vim");
        assert_eq!(shell_quote("my app"), "'my app'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("a;rm -rf /"), "'a;rm -rf /'");
        assert_eq!(shell_quote(""), "''");
        let remove =
            RemoveCommand::for_source(&PackageSourceKind::Dpkg, "x; reboot", false, None).unwrap();
        assert_eq!(remove.commands, ["sudo apt remove 'x; reboot'"]);
    }

    #[test]
    fn windows_only_entries_never_appear_for_linux_records() {
        for source in [
            PackageSourceKind::WindowsRegistry,
            PackageSourceKind::Msi,
            PackageSourceKind::Msix,
            PackageSourceKind::Dpkg,
        ] {
            let mut record = record(source, "x");
            record
                .extra
                .insert("uninstall_string".into(), "x.exe".into());
            let entry = UninstallEntry::for_record_in(&record, &linux());
            assert!(
                !matches!(
                    entry,
                    UninstallEntry::Run(_) | UninstallEntry::OpenSettings(_)
                ),
                "{entry:?}"
            );
        }
    }

    #[test]
    fn unknown_sources_have_no_command() {
        assert!(
            RemoveCommand::for_source(&PackageSourceKind::Other("x".into()), "a", false, None)
                .is_none()
        );
    }
}
