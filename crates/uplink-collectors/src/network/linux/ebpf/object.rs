//! Locating the `uplink-ebpf` ELF object without requiring `bpf-linker`
//! for ordinary (e.g. Windows cross-check) builds.
//!
//! Lookup order:
//! 1. runtime env `UPLINK_EBPF_OBJECT=<path>` (debug builds only; release
//!    builds ignore it and log a warning);
//! 2. embedded bytes when compiled with `RUSTFLAGS="--cfg uplink_ebpf_embed"`
//!    and compile-time `UPLINK_EBPF_OBJECT=<path>` (Linux/Docker release
//!    builds, see `docker/ebpf-build/`);
//! 3. installed `/usr/lib/arcane-uplink/uplink-ebpf.bpf.o`.
//!
//! Without any of these the collector reports "eBPF object not available"
//! and uses the degraded sources.

#![allow(unexpected_cfgs)]

use std::path::{Path, PathBuf};

pub const OBJECT_ENV: &str = "UPLINK_EBPF_OBJECT";
pub const INSTALLED_OBJECT: &str = "/usr/lib/arcane-uplink/uplink-ebpf.bpf.o";

#[cfg(uplink_ebpf_embed)]
static EMBEDDED: &[u8] = include_bytes!(env!("UPLINK_EBPF_OBJECT"));
#[cfg(not(uplink_ebpf_embed))]
static EMBEDDED: &[u8] = &[];

/// ELF bytes copied into 8-byte-aligned storage (aya requires alignment;
/// `include_bytes!` does not guarantee it).
pub struct AlignedObject {
    storage: Vec<u64>,
    len: usize,
    pub origin: String,
}

impl AlignedObject {
    pub fn new(bytes: &[u8], origin: impl Into<String>) -> Self {
        let mut storage = vec![0u64; bytes.len().div_ceil(8)];
        // SAFETY: storage holds at least `bytes.len()` bytes; regions are
        // distinct allocations.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                storage.as_mut_ptr().cast::<u8>(),
                bytes.len(),
            );
        }
        Self {
            storage,
            len: bytes.len(),
            origin: origin.into(),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `len` bytes were initialised in `new`.
        unsafe { std::slice::from_raw_parts(self.storage.as_ptr().cast::<u8>(), self.len) }
    }
}

pub fn embedded() -> bool {
    !EMBEDDED.is_empty()
}

/// Outcome of inspecting the runtime override variable.
#[derive(Debug, PartialEq, Eq)]
pub enum ObjectSource {
    /// Load the object at this path before any other source.
    Override(PathBuf),
    /// The variable is set but this is a release build, so it is not honoured.
    IgnoredOverride,
    /// No override applies; use the embedded or installed object.
    Default,
}

impl ObjectSource {
    pub fn select(env: Option<PathBuf>, is_debug: bool) -> Self {
        match env {
            Some(path) if is_debug => Self::Override(path),
            Some(_) => Self::IgnoredOverride,
            None => Self::Default,
        }
    }
}

/// First available object, or `None`.
pub fn locate() -> Option<AlignedObject> {
    let env = std::env::var_os(OBJECT_ENV).map(PathBuf::from);
    match ObjectSource::select(env, cfg!(debug_assertions)) {
        ObjectSource::Override(path) => {
            if let Ok(bytes) = std::fs::read(&path) {
                return Some(AlignedObject::new(&bytes, path.display().to_string()));
            }
        }
        ObjectSource::IgnoredOverride => {
            tracing::warn!("{OBJECT_ENV} is ignored in release builds");
        }
        ObjectSource::Default => {}
    }
    if embedded() {
        return Some(AlignedObject::new(EMBEDDED, "embedded"));
    }
    std::fs::read(Path::new(INSTALLED_OBJECT))
        .ok()
        .map(|bytes| AlignedObject::new(&bytes, INSTALLED_OBJECT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_is_honoured_only_in_debug_builds() {
        let path = || Some(PathBuf::from("/tmp/x.o"));
        assert_eq!(
            ObjectSource::select(path(), true),
            ObjectSource::Override(PathBuf::from("/tmp/x.o"))
        );
        assert_eq!(
            ObjectSource::select(path(), false),
            ObjectSource::IgnoredOverride
        );
        assert_eq!(ObjectSource::select(None, true), ObjectSource::Default);
        assert_eq!(ObjectSource::select(None, false), ObjectSource::Default);
    }
}
