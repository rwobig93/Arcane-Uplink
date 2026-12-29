//! Whether this process runs inside a Flatpak sandbox, and as which app.
//!
//! The only evidence used is [`Flatpak::INFO_PATH`], which Flatpak puts
//! read-only in the root of every sandbox. On the host only root can create a
//! file there. The `FLATPAK_ID` variable is ignored on purpose: any program
//! can set it, and the answer decides which servers the app trusts.
//!
//! A user can still fake the file for their own processes with a mount
//! namespace of their own, so it proves nothing about other processes.

use std::path::Path;
use std::sync::OnceLock;

/// The sandbox this process runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flatpak {
    app_id: Option<String>,
}

impl Flatpak {
    pub const INFO_PATH: &str = "/.flatpak-info";

    /// The sandbox of this process, `None` outside Flatpak. Read once: a
    /// process cannot enter or leave a sandbox while it runs.
    pub fn current() -> Option<&'static Self> {
        static CURRENT: OnceLock<Option<Flatpak>> = OnceLock::new();
        CURRENT
            .get_or_init(|| {
                cfg!(target_os = "linux")
                    .then(|| Self::read(Path::new(Self::INFO_PATH)))
                    .flatten()
            })
            .as_ref()
    }

    /// Whether this process runs in a Flatpak sandbox.
    pub fn is_active() -> bool {
        Self::current().is_some()
    }

    /// The app id Flatpak started the sandbox for. `None` when the file does
    /// not name a well-formed one.
    pub fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    /// Only a regular file counts, as Flatpak creates it.
    fn read(info: &Path) -> Option<Self> {
        if !std::fs::symlink_metadata(info).is_ok_and(|meta| meta.is_file()) {
            return None;
        }
        Some(Self {
            app_id: std::fs::read_to_string(info)
                .ok()
                .and_then(|text| Self::parse_app_id(&text)),
        })
    }

    /// `name=` of the `[Application]` group.
    fn parse_app_id(text: &str) -> Option<String> {
        let id = text
            .lines()
            .map(str::trim)
            .skip_while(|line| *line != "[Application]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "name").then(|| value.trim())
            })?;
        Self::is_app_id(id).then(|| id.to_owned())
    }

    /// Dot-separated parts of letters, digits, `_` and `-`, so an id is safe
    /// as one path component.
    fn is_app_id(id: &str) -> bool {
        id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "[Application]\nname=dev.arcaneuplink.app\n\
                        runtime=runtime/org.freedesktop.Platform/x86_64/26.08\n\n\
                        [Instance]\ninstance-id=1234\nname=other\n";

    /// A folder of its own per test, removed at the end.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("uplink-flatpak-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_info_file_means_flatpak_and_names_the_app() {
        let folder = Folder::new("info");
        let info = folder.0.join(".flatpak-info");
        assert_eq!(Flatpak::read(&info), None);
        std::fs::write(&info, INFO).unwrap();
        let found = Flatpak::read(&info).expect("in a sandbox");
        assert_eq!(found.app_id(), Some("dev.arcaneuplink.app"));
    }

    #[test]
    fn an_info_file_without_an_app_is_still_flatpak() {
        let folder = Folder::new("empty");
        let info = folder.0.join(".flatpak-info");
        std::fs::write(&info, "").unwrap();
        assert_eq!(Flatpak::read(&info), Some(Flatpak { app_id: None }));
    }

    #[test]
    fn only_a_regular_file_counts() {
        let folder = Folder::new("kind");
        assert_eq!(Flatpak::read(&folder.0), None);
    }

    #[test]
    fn the_app_id_comes_from_the_application_group_only() {
        assert_eq!(
            Flatpak::parse_app_id("[Instance]\nname=other\n[Application]\nname = a.b.c\n"),
            Some("a.b.c".to_owned())
        );
        assert_eq!(Flatpak::parse_app_id("[Instance]\nname=a.b.c\n"), None);
        assert_eq!(
            Flatpak::parse_app_id("[Application]\nruntime=x\n[Instance]\nname=a.b.c\n"),
            None
        );
    }

    #[test]
    fn an_id_that_is_not_one_path_component_is_dropped() {
        for id in ["", "..", "a/b", "../etc", "a..b", "a b", ".a"] {
            let text = format!("[Application]\nname={id}\n");
            assert_eq!(Flatpak::parse_app_id(&text), None, "{id:?}");
        }
    }

    /// The test process itself runs on a host or in a plain container.
    #[test]
    fn a_process_outside_a_sandbox_is_not_flatpak() {
        assert_eq!(
            Flatpak::is_active(),
            cfg!(target_os = "linux") && Path::new(Flatpak::INFO_PATH).is_file()
        );
    }
}
