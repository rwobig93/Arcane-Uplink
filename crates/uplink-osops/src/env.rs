//! Resolves the machine roots the entity policy needs ([`PathEnv`]).
//!
//! [`HostPathEnv::system`] never reads environment variables, so a
//! privileged executor cannot be steered by its caller's environment; it
//! reads the registry on Windows and fixed locations on Linux.

use uplink_core::entity_policy::PathEnv;

pub struct HostPathEnv;

impl HostPathEnv {
    /// The machine's roots, safe for privileged executors. The current
    /// profile is left unset: the executor fills in the requesting user's.
    pub fn system() -> PathEnv {
        #[cfg(windows)]
        {
            windows_env::system()
        }
        #[cfg(not(windows))]
        {
            let swaps = std::fs::read_to_string("/proc/swaps").unwrap_or_default();
            PathEnv::linux().with_swap_files(parse_proc_swaps(&swaps))
        }
    }

    /// The profile folder of the account with `sid`, from the registry
    /// ProfileList; `None` when the SID is malformed or has no profile.
    pub fn profile_of_sid(sid: &str) -> Option<String> {
        #[cfg(windows)]
        {
            windows_env::profile_of_sid(sid)
        }
        #[cfg(not(windows))]
        {
            let _ = sid;
            None
        }
    }

    /// [`Self::system`] plus the signed-in user's profile from the
    /// environment, for the app acting as that user.
    pub fn for_current_user() -> PathEnv {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let profile = std::env::var(variable)
            .ok()
            .filter(|value| !value.is_empty());
        Self::system().with_current_profile(profile)
    }
}

/// Swap files (not partitions) from `/proc/swaps`. Paths are escaped like
/// mountinfo (`\040` for a space).
pub fn parse_proc_swaps(text: &str) -> Vec<String> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next()?;
            let kind = fields.next()?;
            (kind == "file").then(|| crate::volumes::unescape_mount_field(name))
        })
        .collect()
}

#[cfg(windows)]
mod windows_env {
    use windows::core::PCWSTR;
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };

    use crate::win;
    use uplink_core::entity_policy::PathEnv;

    const CURRENT_VERSION_NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
    const PROFILE_LIST: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";

    pub(super) fn system() -> PathEnv {
        let system_root =
            read_string(CURRENT_VERSION_NT, "SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut env = PathEnv::windows(&system_root);
        let drive = system_root.get(..2).unwrap_or("C:").to_string();
        let expand = |value: String| {
            value
                .replace("%SystemDrive%", &drive)
                .replace("%SystemRoot%", &system_root)
        };

        let program_dirs: Vec<String> = ["ProgramFilesDir", "ProgramFilesDir (x86)"]
            .iter()
            .filter_map(|name| read_string(CURRENT_VERSION, name))
            .map(expand)
            .collect();
        if !program_dirs.is_empty() {
            env.program_dirs = program_dirs;
        }
        if let Some(program_data) = read_string(PROFILE_LIST, "ProgramData").map(expand) {
            env.program_data = Some(program_data);
        }
        if let Some(users) = read_string(PROFILE_LIST, "ProfilesDirectory").map(expand) {
            env.users_root = Some(users);
        }
        let profiles = profile_paths().into_iter().map(expand).collect();
        env = env.with_profiles(profiles);

        let mut agent_dirs = Vec::new();
        if let Some(program_data) = &env.program_data {
            agent_dirs.push(format!(r"{program_data}\ArcaneUplink"));
        }
        if let Some(program_files) = env.program_dirs.first() {
            agent_dirs.push(format!(r"{program_files}\Arcane Uplink"));
        }
        env.with_agent_dirs(agent_dirs)
    }

    pub(super) fn profile_of_sid(sid: &str) -> Option<String> {
        let well_formed = sid.strip_prefix("S-1-").is_some_and(|rest| {
            rest.split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
        if !well_formed {
            return None;
        }
        let path = read_string(&format!(r"{PROFILE_LIST}\{sid}"), "ProfileImagePath")?;
        Some(expand_environment(&path))
    }

    /// Expands `%VAR%` references from the machine environment, so the stored
    /// REG_EXPAND_SZ form (for example `%systemroot%\system32\config\systemprofile`)
    /// becomes a real path. Unknown references are left as they are.
    pub(super) fn expand_environment(value: &str) -> String {
        let source = win::wide(value);
        // SAFETY: a null destination asks for the required length.
        let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR(source.as_ptr()), None) };
        if needed == 0 {
            return value.to_string();
        }
        let mut buffer = vec![0u16; needed as usize];
        // SAFETY: the buffer holds `needed` writable elements.
        let written =
            unsafe { ExpandEnvironmentStringsW(PCWSTR(source.as_ptr()), Some(&mut buffer)) };
        if written == 0 || written > needed {
            return value.to_string();
        }
        win::from_wide(&buffer)
    }

    fn read_string(key: &str, value: &str) -> Option<String> {
        let key = win::wide(key);
        let value = win::wide(value);
        let mut buffer = vec![0u16; 1024];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the buffer and its byte length are passed together.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        status
            .is_ok()
            .then(|| win::from_wide(&buffer))
            .filter(|s| !s.is_empty())
    }

    /// `ProfileImagePath` of every profile in the ProfileList.
    fn profile_paths() -> Vec<String> {
        let mut paths = Vec::new();
        let list = win::wide(PROFILE_LIST);
        let mut key = HKEY::default();
        // SAFETY: out parameter for the opened key.
        if unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(list.as_ptr()),
                None,
                KEY_READ,
                &mut key,
            )
        }
        .is_err()
        {
            return paths;
        }
        for index in 0.. {
            let mut name = vec![0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: the buffer and its length are passed together.
            let status = unsafe {
                RegEnumKeyExW(
                    key,
                    index,
                    Some(windows::core::PWSTR(name.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status.is_err() {
                break;
            }
            let sid = String::from_utf16_lossy(&name[..len as usize]);
            if let Some(path) = read_string(&format!(r"{PROFILE_LIST}\{sid}"), "ProfileImagePath") {
                paths.push(expand_environment(&path));
            }
        }
        // SAFETY: closes the key opened above.
        let _ = unsafe { RegCloseKey(key) };
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_files_are_read_from_proc_swaps() {
        let text = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/dev/nvme0n1p3                          partition\t8388604\t\t0\t\t-2\n/swapfile                               file\t\t2097148\t\t0\t\t-3\n/var/my\\040swap                          file\t\t1024\t\t0\t\t-4\n";
        assert_eq!(parse_proc_swaps(text), ["/swapfile", "/var/my swap"]);
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_system_roots_come_from_the_registry() {
        let env = HostPathEnv::system();
        let root = env.system_root.clone().unwrap();
        assert!(root.to_ascii_lowercase().ends_with("\\windows"), "{root}");
        assert!(env
            .program_dirs
            .iter()
            .any(|dir| dir.ends_with("Program Files")));
        assert!(env.users_root.is_some());
        assert!(!env.profiles.is_empty());
        assert!(env.current_profile.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_profile_is_found_by_sid_and_bad_sids_are_refused() {
        let profile = HostPathEnv::profile_of_sid("S-1-5-18").unwrap();
        assert!(
            profile.to_ascii_lowercase().ends_with("systemprofile"),
            "{profile}"
        );
        assert!(!profile.contains('%'));
        let expanded = windows_env::expand_environment(r"%systemroot%\system32");
        assert!(!expanded.contains('%'), "{expanded}");
        assert_eq!(
            windows_env::expand_environment("%NoSuchVariableHere%\\x"),
            "%NoSuchVariableHere%\\x"
        );
        assert_eq!(HostPathEnv::profile_of_sid(r"S-1-5-18\..\x"), None);
        assert_eq!(HostPathEnv::profile_of_sid("S-1-5-21-1-2-3-999999"), None);
    }
}
