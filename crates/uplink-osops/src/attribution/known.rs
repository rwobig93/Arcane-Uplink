//! Well-known locations: caches, temp folders, logs, crash dumps, update
//! caches, component stores, containers and VM disks, each with a category,
//! a safety note and a cleanup hint.

use std::collections::HashMap;

use super::{Category, PathStyle, PathTrie, Safety, TrieCursor};

/// One rule of the table. `pattern` uses `{NAME}` placeholders from
/// [`PathEnv`] and `*` for exactly one path segment.
#[derive(Debug, Clone, Copy)]
struct Rule {
    pattern: &'static str,
    category: Category,
    safety: Safety,
    label: &'static str,
    hint: &'static str,
}

const fn rule(
    pattern: &'static str,
    category: Category,
    safety: Safety,
    label: &'static str,
    hint: &'static str,
) -> Rule {
    Rule {
        pattern,
        category,
        safety,
        label,
        hint,
    }
}

const fn tool(command: &'static str) -> Safety {
    Safety::UseTool {
        command: Some(command),
    }
}

const BROWSER_HINT: &str =
    "Clear it from the browser's settings (clear browsing data, cached images and files)";

#[rustfmt::skip]
const WINDOWS_RULES: &[Rule] = &[
    rule("{TEMP}", Category::Temp, Safety::SafeToClear, "Your temporary files",
        "Apps leave temporary files here. Close your apps first; files in use are skipped"),
    rule(r"{SystemRoot}\Temp", Category::Temp, Safety::SafeToClear, "Windows temporary files",
        "Disk Cleanup's \"Temporary files\" clears these"),
    rule(r"{SystemRoot}\SoftwareDistribution\Download", Category::UpdateCache, tool("cleanmgr"),
        "Windows Update downloads",
        "Use Disk Cleanup, \"Clean up system files\", then \"Windows Update Cleanup\""),
    rule(r"{SystemRoot}\WinSxS", Category::ComponentStore,
        tool("DISM /Online /Cleanup-Image /StartComponentCleanup"), "Windows component store",
        "Never delete files here. DISM removes superseded components (needs administrator)"),
    rule(r"{SystemRoot}\Installer", Category::SystemReserved, Safety::ManagedBySystem,
        "Windows Installer cache",
        "Windows needs these to repair and remove apps. Never delete them by hand"),
    rule(r"{SystemDrive}\pagefile.sys", Category::SystemReserved, Safety::ManagedBySystem,
        "Page file",
        "Change its size in Advanced system settings, Performance, Virtual memory"),
    rule(r"{SystemDrive}\hiberfil.sys", Category::SystemReserved, Safety::ManagedBySystem,
        "Hibernation file",
        "Turning hibernation off removes it: powercfg /hibernate off (needs administrator)"),
    rule(r"{SystemDrive}\swapfile.sys", Category::SystemReserved, Safety::ManagedBySystem,
        "Swap file", "Managed together with the page file"),
    rule(r"*\System Volume Information", Category::SystemReserved,
        tool("vssadmin list shadowstorage"), "Restore points and shadow copies",
        "Change how much space restore points may use in System Protection"),
    rule(r"*\$Recycle.Bin", Category::Trash, Safety::UseTool { command: None }, "Recycle Bin",
        "Empty the Recycle Bin to free this space; emptied files cannot be restored"),
    rule(r"{LOCALAPPDATA}\CrashDumps", Category::CrashDumps, Safety::SafeToClear,
        "App crash dumps", "Only needed when reporting a crash"),
    rule(r"{SystemRoot}\Minidump", Category::CrashDumps, Safety::SafeToClear,
        "Windows crash dumps", "Only needed to diagnose a past crash"),
    rule(r"{SystemRoot}\MEMORY.DMP", Category::CrashDumps, Safety::SafeToClear,
        "Full memory dump", "Only needed to diagnose a past crash"),
    rule(r"{SystemRoot}\LiveKernelReports", Category::CrashDumps, Safety::SafeToClear,
        "Driver and hardware failure reports", "Only needed to diagnose a past failure"),
    rule(r"{LOCALAPPDATA}\Google\Chrome\User Data\*\Cache", Category::BrowserCache,
        Safety::SafeToClear, "Chrome cache", BROWSER_HINT),
    rule(r"{LOCALAPPDATA}\Google\Chrome\User Data\*\Code Cache", Category::BrowserCache,
        Safety::SafeToClear, "Chrome code cache", BROWSER_HINT),
    rule(r"{LOCALAPPDATA}\Microsoft\Edge\User Data\*\Cache", Category::BrowserCache,
        Safety::SafeToClear, "Edge cache", BROWSER_HINT),
    rule(r"{LOCALAPPDATA}\Microsoft\Edge\User Data\*\Code Cache", Category::BrowserCache,
        Safety::SafeToClear, "Edge code cache", BROWSER_HINT),
    rule(r"{LOCALAPPDATA}\Mozilla\Firefox\Profiles\*\cache2", Category::BrowserCache,
        Safety::SafeToClear, "Firefox cache", BROWSER_HINT),
    rule(r"{LOCALAPPDATA}\Docker\wsl", Category::ContainersAndVms, tool("docker system prune"),
        "Docker Desktop data",
        "Remove unused images and containers, or use Docker Desktop's Clean / Purge data"),
    rule(r"{LOCALAPPDATA}\Packages\*\LocalState\ext4.vhdx", Category::ContainersAndVms,
        tool("wsl --manage <distro> --set-sparse true"), "WSL Linux disk",
        "This disk grows but does not shrink on its own. Recent WSL versions can make it \
         sparse; check wsl --help for the option on your version"),
    rule(r"{HOME}\.cargo\registry", Category::DeveloperCache, Safety::SafeToClear,
        "Rust crate cache", "cargo downloads crates again when a build needs them"),
    rule(r"{HOME}\.nuget\packages", Category::DeveloperCache,
        tool("dotnet nuget locals all --clear"), "NuGet package cache",
        "Packages are restored again when a build needs them"),
    rule(r"{LOCALAPPDATA}\npm-cache", Category::DeveloperCache, tool("npm cache clean --force"),
        "npm cache", "npm downloads packages again when needed"),
    rule(r"{LOCALAPPDATA}\pip\Cache", Category::DeveloperCache, tool("pip cache purge"),
        "pip cache", "pip downloads packages again when needed"),
    rule(r"{HOME}\.gradle\caches", Category::DeveloperCache, Safety::SafeToClear,
        "Gradle cache", "Gradle downloads dependencies again when a build needs them"),
    rule(r"{HOME}\.m2\repository", Category::DeveloperCache, Safety::SafeToClear,
        "Maven repository", "Maven downloads dependencies again when a build needs them"),
    rule(r"{HOME}\Downloads", Category::Downloads, Safety::Personal, "Downloads",
        "Your downloaded files; review them yourself"),
];

#[rustfmt::skip]
const LINUX_RULES: &[Rule] = &[
    rule("{XDG_CACHE_HOME}", Category::Cache, Safety::SafeToClear, "Your app caches",
        "Apps rebuild their caches; close them first"),
    rule("{XDG_CACHE_HOME}/thumbnails", Category::Cache, Safety::SafeToClear, "Thumbnails",
        "File managers recreate thumbnails when needed"),
    rule("/tmp", Category::Temp, Safety::SafeToClear, "Temporary files",
        "Cleared at restart on most systems"),
    rule("/var/tmp", Category::Temp, Safety::SafeToClear, "Temporary files kept across restarts",
        "systemd-tmpfiles removes old files here"),
    rule("/var/cache/apt/archives", Category::PackageCache, tool("sudo apt clean"),
        "Downloaded packages", "Installed packages do not need these"),
    rule("/var/cache/dnf", Category::PackageCache, tool("sudo dnf clean all"),
        "Package manager cache", "Installed packages do not need these"),
    rule("/var/cache/pacman/pkg", Category::PackageCache, tool("sudo paccache -r"),
        "Downloaded packages", "paccache keeps the last versions for downgrades"),
    rule("/var/log/journal", Category::Logs, tool("sudo journalctl --vacuum-size=500M"),
        "System journal", "Shrink it with journalctl instead of deleting files"),
    rule("/var/log", Category::Logs, Safety::ManagedBySystem, "System logs",
        "logrotate trims these; only old rotated files are safe to remove"),
    rule("/var/lib/systemd/coredump", Category::CrashDumps, Safety::SafeToClear, "Crash dumps",
        "Only needed to diagnose a past crash"),
    rule("{HOME}/.local/share/Trash", Category::Trash, Safety::UseTool { command: None }, "Trash",
        "Empty the Trash from your file manager"),
    rule("/var/lib/docker", Category::ContainersAndVms, tool("docker system prune"),
        "Docker images and containers", "Remove unused images, containers and build cache"),
    rule("/var/lib/containers", Category::ContainersAndVms, tool("podman system prune"),
        "Podman images and containers", "Remove unused images and containers"),
    rule("{HOME}/.local/share/containers", Category::ContainersAndVms,
        tool("podman system prune"), "Podman images and containers",
        "Remove unused images and containers"),
    rule("/var/lib/flatpak", Category::PackageCache, tool("flatpak uninstall --unused"),
        "Flatpak apps and runtimes", "Removes runtimes no installed app uses"),
    rule("{HOME}/.local/share/flatpak", Category::PackageCache, tool("flatpak uninstall --unused"),
        "Flatpak apps and runtimes", "Removes runtimes no installed app uses"),
    rule("/var/lib/snapd/snaps", Category::PackageCache,
        tool("sudo snap set system refresh.retain=2"), "Snap revisions",
        "Snap keeps old revisions of each app; keep fewer of them"),
    rule("/var/lib/libvirt/images", Category::ContainersAndVms, Safety::Personal,
        "Virtual machine disks", "Remove machines you no longer need from virt-manager"),
    rule("{HOME}/.cargo/registry", Category::DeveloperCache, Safety::SafeToClear,
        "Rust crate cache", "cargo downloads crates again when a build needs them"),
    rule("{HOME}/.rustup/toolchains", Category::DeveloperCache,
        tool("rustup toolchain uninstall <name>"), "Rust toolchains",
        "Remove toolchains you no longer use"),
    rule("{HOME}/.nuget/packages", Category::DeveloperCache,
        tool("dotnet nuget locals all --clear"), "NuGet package cache",
        "Packages are restored again when a build needs them"),
    rule("{HOME}/.npm", Category::DeveloperCache, tool("npm cache clean --force"), "npm cache",
        "npm downloads packages again when needed"),
    rule("{XDG_CACHE_HOME}/pip", Category::DeveloperCache, tool("pip cache purge"), "pip cache",
        "pip downloads packages again when needed"),
    rule("{HOME}/.gradle/caches", Category::DeveloperCache, Safety::SafeToClear, "Gradle cache",
        "Gradle downloads dependencies again when a build needs them"),
    rule("{HOME}/.m2/repository", Category::DeveloperCache, Safety::SafeToClear,
        "Maven repository", "Maven downloads dependencies again when a build needs them"),
    rule("{HOME}/Downloads", Category::Downloads, Safety::Personal, "Downloads",
        "Your downloaded files; review them yourself"),
];

/// Values for the table's placeholders.
#[derive(Debug, Clone)]
pub struct PathEnv {
    style: PathStyle,
    vars: HashMap<String, String>,
}

impl PathEnv {
    pub fn new<K: Into<String>, V: Into<String>>(
        style: PathStyle,
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            style,
            vars: vars
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .filter(|(_, value): &(String, String)| !value.is_empty())
                .collect(),
        }
    }

    /// This process's environment.
    pub fn current() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let mut vars: Vec<(&str, String)> = Vec::new();
        if cfg!(windows) {
            for name in [
                "LOCALAPPDATA",
                "APPDATA",
                "TEMP",
                "SystemRoot",
                "ProgramData",
                "SystemDrive",
            ] {
                if let Some(value) = var(name) {
                    vars.push((name, value));
                }
            }
            if let Some(home) = var("USERPROFILE") {
                vars.push(("HOME", home));
            }
        } else if let Some(home) = var("HOME") {
            let cache = var("XDG_CACHE_HOME").unwrap_or_else(|| format!("{home}/.cache"));
            vars.push(("XDG_CACHE_HOME", cache));
            vars.push(("HOME", home));
        }
        Self::new(PathStyle::native(), vars)
    }

    pub fn style(&self) -> PathStyle {
        self.style
    }

    /// The pattern with every placeholder replaced, or `None` when one is
    /// not set.
    fn expand(&self, pattern: &str) -> Option<String> {
        let mut out = String::with_capacity(pattern.len() + 32);
        let mut rest = pattern;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let end = rest[start..].find('}')? + start;
            out.push_str(self.vars.get(&rest[start + 1..end])?);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    }
}

/// A rule with its placeholders filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownLocation {
    pub pattern: String,
    pub category: Category,
    pub safety: Safety,
    pub label: &'static str,
    pub hint: &'static str,
}

#[derive(Debug, Clone)]
pub struct KnownLocations {
    locations: Vec<KnownLocation>,
    trie: PathTrie<usize>,
}

impl KnownLocations {
    pub fn for_current_user() -> Self {
        Self::for_env(&PathEnv::current())
    }

    /// The table for the environment's platform; rules with an unset
    /// placeholder are left out.
    pub fn for_env(env: &PathEnv) -> Self {
        let rules = match env.style {
            PathStyle::Windows => WINDOWS_RULES,
            PathStyle::Unix => LINUX_RULES,
        };
        let mut trie = PathTrie::new(env.style);
        let mut locations = Vec::with_capacity(rules.len());
        for rule in rules {
            let Some(pattern) = env.expand(rule.pattern) else {
                continue;
            };
            trie.insert(&pattern, locations.len());
            locations.push(KnownLocation {
                pattern,
                category: rule.category,
                safety: rule.safety,
                label: rule.label,
                hint: rule.hint,
            });
        }
        Self { locations, trie }
    }

    pub fn locations(&self) -> &[KnownLocation] {
        &self.locations
    }

    pub fn style(&self) -> PathStyle {
        self.trie.style()
    }

    /// The most specific location containing `path`.
    pub fn find(&self, path: &str) -> Option<&KnownLocation> {
        self.trie
            .longest_prefix(path)
            .map(|&index| &self.locations[index])
    }

    /// Starts a top-down walk at a scan root's path.
    pub fn cursor(&self, root_path: &str) -> TrieCursor {
        self.trie.walk(root_path)
    }

    /// Steps into a child named `name` (not yet folded).
    pub fn step(&self, cursor: &TrieCursor, name: &str) -> TrieCursor {
        if cursor.is_dead() {
            return TrieCursor::default();
        }
        self.trie.step(cursor, &self.trie.style().fold(name))
    }

    /// The location that starts exactly at the cursor.
    pub fn at(&self, cursor: &TrieCursor) -> Option<&KnownLocation> {
        self.trie.value(cursor).map(|&index| &self.locations[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windows() -> KnownLocations {
        KnownLocations::for_env(&PathEnv::new(
            PathStyle::Windows,
            [
                ("LOCALAPPDATA", r"C:\Users\me\AppData\Local"),
                ("TEMP", r"C:\Users\me\AppData\Local\Temp"),
                ("SystemRoot", r"C:\Windows"),
                ("SystemDrive", "C:"),
                ("HOME", r"C:\Users\me"),
            ],
        ))
    }

    fn linux() -> KnownLocations {
        KnownLocations::for_env(&PathEnv::new(
            PathStyle::Unix,
            [("HOME", "/home/me"), ("XDG_CACHE_HOME", "/home/me/.cache")],
        ))
    }

    #[test]
    fn temp_under_local_app_data_is_safe_to_clear() {
        let known = windows();
        let found = known.find(r"C:\Users\me\AppData\Local\Temp\a").unwrap();
        assert_eq!(found.category, Category::Temp);
        assert_eq!(found.safety, Safety::SafeToClear);
    }

    #[test]
    fn winsxs_points_at_dism() {
        let known = windows();
        let found = known.find(r"c:\windows\winsxs\x").unwrap();
        assert_eq!(found.category, Category::ComponentStore);
        assert!(matches!(
            found.safety,
            Safety::UseTool { command: Some(command) } if command.contains("StartComponentCleanup")
        ));
    }

    #[test]
    fn journal_and_docker_carry_their_tools() {
        let known = linux();
        let journal = known.find("/var/log/journal/0123abcd").unwrap();
        assert_eq!(journal.category, Category::Logs);
        assert!(
            matches!(journal.safety, Safety::UseTool { command: Some(c) } if c.contains("--vacuum-size"))
        );
        assert_eq!(known.find("/var/log/syslog").unwrap().label, "System logs");
        let docker = known.find("/var/lib/docker/overlay2").unwrap();
        assert!(
            matches!(docker.safety, Safety::UseTool { command: Some(c) } if c.contains("prune"))
        );
    }

    #[test]
    fn wildcards_match_exactly_one_segment() {
        let known = windows();
        let profile = r"C:\Users\me\AppData\Local\Google\Chrome\User Data";
        assert_eq!(
            known
                .find(&format!(r"{profile}\Default\Cache\f_0001"))
                .unwrap()
                .category,
            Category::BrowserCache
        );
        assert!(known
            .find(&format!(r"{profile}\Default\Sub\Cache"))
            .is_none());
        assert_eq!(
            known
                .find(r"D:\System Volume Information\x")
                .unwrap()
                .category,
            Category::SystemReserved
        );
    }

    #[test]
    fn missing_placeholders_drop_their_rules() {
        let known = KnownLocations::for_env(&PathEnv::new(PathStyle::Unix, [("HOME", "/h")]));
        assert!(known.locations().iter().all(|l| !l.pattern.contains('{')));
        assert!(known.find("/h/.cache/x").is_none());
        assert!(known.find("/tmp/x").is_some());
    }

    #[test]
    fn a_top_down_walk_finds_the_deepest_rule() {
        let known = linux();
        let root = known.cursor("/");
        let home = known.step(&root, "home");
        let me = known.step(&home, "me");
        let cache = known.step(&me, ".cache");
        assert_eq!(known.at(&cache).unwrap().category, Category::Cache);
        let pip = known.step(&cache, "pip");
        assert_eq!(known.at(&pip).unwrap().category, Category::DeveloperCache);
        assert!(known.at(&known.step(&pip, "http")).is_none());
    }
}
