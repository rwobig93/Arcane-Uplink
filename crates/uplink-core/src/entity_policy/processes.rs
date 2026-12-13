//! Critical processes that must not be ended, and those that need a warning.

use serde::{Deserialize, Serialize};

use super::paths::{NormalPath, PathEnv};
use super::tables;
use super::{OsFlavor, Verdict};

/// Facts about a live process, gathered by the executor that opened it (never
/// taken from the client's request).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessFacts {
    pub pid: u32,
    /// Image name on Windows, `comm` (at most 15 bytes) on Linux.
    pub name: String,
    #[serde(default)]
    pub exe_path: Option<String>,
    /// Windows `IsProcessCritical`; `None` when it could not be read.
    #[serde(default)]
    pub is_critical_flag: Option<bool>,
    /// Linux `PF_KTHREAD`.
    #[serde(default)]
    pub is_kernel_thread: bool,
    #[serde(default)]
    pub is_self_agent: bool,
    /// The Arcane Uplink app that asked for the action.
    #[serde(default)]
    pub is_self_app: bool,
}

/// Decides whether a process may be ended.
pub struct ProcessPolicy;

impl ProcessPolicy {
    /// `env` supplies `%SystemRoot%`, which decides whether a protected image
    /// name is the real system binary.
    pub fn check(facts: &ProcessFacts, env: &PathEnv, os: OsFlavor) -> Verdict {
        match os {
            OsFlavor::Windows => Self::check_windows(facts, env),
            OsFlavor::Linux => Self::check_linux(facts),
        }
    }

    fn check_windows(facts: &ProcessFacts, env: &PathEnv) -> Verdict {
        if facts.pid == 0 || facts.pid == 4 {
            return Verdict::denied(tables::WIN_KERNEL_PROCESS);
        }
        if facts.is_self_agent {
            return Verdict::denied(tables::AGENT_PROCESS);
        }
        if facts.is_critical_flag == Some(true) {
            return Verdict::denied(tables::WIN_CRITICAL_PROCESS);
        }
        if facts.exe_path.is_none()
            && tables::WIN_PSEUDO_PROCESSES
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&facts.name))
        {
            return Verdict::denied(tables::WIN_KERNEL_PROCESS);
        }

        let exe = facts
            .exe_path
            .as_deref()
            .map(|path| path.strip_prefix("\\\\?\\").unwrap_or(path))
            .map(|path| NormalPath::parse(path, OsFlavor::Windows));
        let image = match &exe {
            Some(Ok(path)) => path.file_name().unwrap_or(&facts.name).to_string(),
            _ => facts.name.clone(),
        };
        let system_root = env
            .system_root
            .as_deref()
            .and_then(|root| NormalPath::parse(root, OsFlavor::Windows).ok());
        let in_folder = |folder: Option<NormalPath>| match (&exe, folder) {
            // The location is unknown, so the name alone decides.
            (None, _) => true,
            (Some(Ok(path)), Some(folder)) => {
                path.parent().is_some_and(|parent| parent.same_as(&folder))
            }
            _ => false,
        };

        let is = |name: &str| image.eq_ignore_ascii_case(name);
        if tables::WIN_CRITICAL_IMAGES.iter().any(|name| is(name))
            && in_folder(system_root.as_ref().map(|root| root.join("System32")))
        {
            return Verdict::denied(tables::WIN_CRITICAL_PROCESS);
        }
        if facts.is_self_app {
            return Verdict::warn(tables::SELF_APP_WARNING);
        }
        if is("explorer.exe") && in_folder(system_root.clone()) {
            return Verdict::warn(tables::EXPLORER_WARNING);
        }
        if is("svchost.exe") && in_folder(system_root.map(|root| root.join("System32"))) {
            return Verdict::warn(tables::SVCHOST_WARNING);
        }
        Verdict::Allowed
    }

    fn check_linux(facts: &ProcessFacts) -> Verdict {
        if facts.pid == 1 {
            return Verdict::denied(tables::LINUX_INIT);
        }
        if facts.is_kernel_thread {
            return Verdict::denied(tables::LINUX_KERNEL_THREAD);
        }
        let exe = facts
            .exe_path
            .as_deref()
            .map(|path| path.strip_suffix(" (deleted)").unwrap_or(path));
        if facts.is_self_agent || exe == Some(tables::LINUX_AGENT_EXE) {
            return Verdict::denied(tables::AGENT_PROCESS);
        }
        let exe_name = exe.and_then(|path| path.rsplit('/').next());
        let named = |name: &str| match exe_name {
            Some(exe_name) => exe_name == name,
            None => comm_matches(&facts.name, name),
        };
        // A user binary that copies a core daemon's name stays endable.
        let from_system = exe.is_none_or(|path| {
            ["/usr/", "/bin/", "/sbin/", "/lib/", "/lib64/"]
                .iter()
                .any(|prefix| path.starts_with(prefix))
        });
        if from_system && tables::LINUX_CORE_PROCESSES.iter().any(|name| named(name)) {
            return Verdict::denied(tables::LINUX_CORE_PROCESS);
        }
        if facts.is_self_app {
            return Verdict::warn(tables::SELF_APP_WARNING);
        }
        if tables::LINUX_DISPLAY_PROCESSES
            .iter()
            .any(|name| named(name))
        {
            return Verdict::warn(tables::DISPLAY_WARNING);
        }
        Verdict::Allowed
    }
}

/// `comm` is truncated to 15 bytes, so a 15-byte `comm` matches any longer
/// name that starts with it.
fn comm_matches(comm: &str, name: &str) -> bool {
    comm == name || (comm.len() == 15 && name.starts_with(comm))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(name: &str, exe: Option<&str>) -> Verdict {
        let facts = ProcessFacts {
            pid: 1234,
            name: name.into(),
            exe_path: exe.map(Into::into),
            ..ProcessFacts::default()
        };
        ProcessPolicy::check(&facts, &PathEnv::windows("C:\\Windows"), OsFlavor::Windows)
    }

    fn linux(facts: ProcessFacts) -> Verdict {
        ProcessPolicy::check(&facts, &PathEnv::linux(), OsFlavor::Linux)
    }

    #[test]
    fn windows_critical_images_only_from_system32() {
        assert!(win("csrss.exe", Some("C:\\Windows\\System32\\csrss.exe")).is_denied());
        assert!(win("LSASS.EXE", Some("c:\\windows\\system32\\lsass.exe")).is_denied());
        assert!(win("csrss.exe", Some("\\\\?\\C:\\Windows\\System32\\csrss.exe")).is_denied());
        assert_eq!(
            win("csrss.exe", Some("C:\\Users\\a\\Downloads\\csrss.exe")),
            Verdict::Allowed
        );
        assert!(win("csrss.exe", None).is_denied());
        assert!(win("Registry", None).is_denied());
        assert!(win("Memory Compression", None).is_denied());
        assert_eq!(
            win("notepad.exe", Some("C:\\Windows\\System32\\notepad.exe")),
            Verdict::Allowed
        );
    }

    #[test]
    fn windows_kernel_pids_flags_and_agent() {
        let env = PathEnv::windows("C:\\Windows");
        for pid in [0, 4] {
            let facts = ProcessFacts {
                pid,
                name: "System".into(),
                ..ProcessFacts::default()
            };
            assert!(ProcessPolicy::check(&facts, &env, OsFlavor::Windows).is_denied());
        }
        let critical = ProcessFacts {
            pid: 900,
            name: "anything.exe".into(),
            exe_path: Some("D:\\tools\\anything.exe".into()),
            is_critical_flag: Some(true),
            ..ProcessFacts::default()
        };
        assert!(ProcessPolicy::check(&critical, &env, OsFlavor::Windows).is_denied());
        let agent = ProcessFacts {
            pid: 901,
            name: "uplink-agent.exe".into(),
            is_self_agent: true,
            ..ProcessFacts::default()
        };
        assert!(ProcessPolicy::check(&agent, &env, OsFlavor::Windows).is_denied());
    }

    #[test]
    fn windows_warnings() {
        assert!(win("explorer.exe", Some("C:\\Windows\\explorer.exe")).needs_acknowledgement());
        assert!(
            win("svchost.exe", Some("C:\\Windows\\System32\\svchost.exe")).needs_acknowledgement()
        );
        assert_eq!(
            win("explorer.exe", Some("D:\\x\\explorer.exe")),
            Verdict::Allowed
        );
        let app = ProcessFacts {
            pid: 77,
            name: "uplink-ui.exe".into(),
            exe_path: Some("C:\\Program Files\\Arcane Uplink\\uplink-ui.exe".into()),
            is_self_app: true,
            ..ProcessFacts::default()
        };
        let verdict =
            ProcessPolicy::check(&app, &PathEnv::windows("C:\\Windows"), OsFlavor::Windows);
        assert_eq!(verdict, Verdict::warn(tables::SELF_APP_WARNING));
    }

    #[test]
    fn linux_init_kernel_threads_and_daemons() {
        assert!(linux(ProcessFacts {
            pid: 1,
            name: "systemd".into(),
            ..ProcessFacts::default()
        })
        .is_denied());
        assert!(linux(ProcessFacts {
            pid: 2,
            name: "kthreadd".into(),
            is_kernel_thread: true,
            ..ProcessFacts::default()
        })
        .is_denied());
        let journald = ProcessFacts {
            pid: 300,
            name: "systemd-journal".into(),
            exe_path: Some("/usr/lib/systemd/systemd-journald".into()),
            ..ProcessFacts::default()
        };
        assert!(linux(journald).is_denied());
        let truncated = ProcessFacts {
            pid: 301,
            name: "systemd-journal".into(),
            ..ProcessFacts::default()
        };
        assert!(linux(truncated).is_denied());
        let impostor = ProcessFacts {
            pid: 302,
            name: "polkitd".into(),
            exe_path: Some("/home/a/bin/polkitd".into()),
            ..ProcessFacts::default()
        };
        assert_eq!(linux(impostor), Verdict::Allowed);
        let helper = ProcessFacts {
            pid: 303,
            name: "uplink-agent".into(),
            exe_path: Some("/usr/bin/uplink-agent".into()),
            ..ProcessFacts::default()
        };
        assert!(linux(helper).is_denied());
    }

    #[test]
    fn linux_warnings() {
        let shell = ProcessFacts {
            pid: 500,
            name: "gnome-shell".into(),
            exe_path: Some("/usr/bin/gnome-shell".into()),
            ..ProcessFacts::default()
        };
        assert!(linux(shell).needs_acknowledgement());
        let app = ProcessFacts {
            pid: 501,
            name: "uplink-ui".into(),
            is_self_app: true,
            ..ProcessFacts::default()
        };
        assert!(linux(app).needs_acknowledgement());
        let other = ProcessFacts {
            pid: 502,
            name: "sleep".into(),
            exe_path: Some("/usr/bin/sleep".into()),
            ..ProcessFacts::default()
        };
        assert_eq!(linux(other), Verdict::Allowed);
    }
}
