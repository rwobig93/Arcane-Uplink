//! Locating the `uplink-ebpf` ELF object without requiring `bpf-linker`
//! for ordinary (e.g. Windows cross-check) builds.
//!
//! Lookup order:
//! 1. runtime env `UPLINK_EBPF_OBJECT=<path>`;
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

/// First available object, or `None`.
pub fn locate() -> Option<AlignedObject> {
    if let Some(path) = std::env::var_os(OBJECT_ENV).map(PathBuf::from) {
        if let Ok(bytes) = std::fs::read(&path) {
            return Some(AlignedObject::new(&bytes, path.display().to_string()));
        }
    }
    if embedded() {
        return Some(AlignedObject::new(EMBEDDED, "embedded"));
    }
    std::fs::read(Path::new(INSTALLED_OBJECT))
        .ok()
        .map(|bytes| AlignedObject::new(&bytes, INSTALLED_OBJECT))
}
