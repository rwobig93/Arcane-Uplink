//! Scratch folders for destructive tests. Everything these tests create or
//! delete lives under `<repo>/temp/osops-tests/`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// A fresh, empty scratch folder for one test, as an absolute path with no
/// `..` segments (the path policy refuses those).
pub fn scratch(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp/osops-tests");
    std::fs::create_dir_all(&base).expect("create scratch base");
    let base = plain(std::fs::canonicalize(&base).expect("canonical scratch base"));
    let dir = base.join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clear old scratch");
    }
    std::fs::create_dir_all(&dir).expect("create scratch");
    assert!(dir.starts_with(&base) && dir.to_string_lossy().contains("osops-tests"));
    dir
}

/// Drops the `\\?\` prefix `canonicalize` adds on Windows.
pub fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

pub fn write(path: &Path, bytes: usize) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(path, vec![b'x'; bytes]).expect("write file");
}

/// Creates a directory junction (Windows) or symlink (Linux) at `link`.
/// `mklink /J` needs no privilege, unlike symbolic links on Windows.
pub fn link_dir(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|out| out.status.success())
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs()
}
