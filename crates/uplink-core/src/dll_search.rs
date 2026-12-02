//! Process-wide DLL search-order hardening for the Windows binaries.

/// Restricts DLL loading to System32 and the application directory and removes
/// the current directory from the search path. Call first in `main`, before
/// any library is loaded. No-op on other platforms.
#[cfg(windows)]
pub fn harden() -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::{
        SetDefaultDllDirectories, SetDllDirectoryW, LOAD_LIBRARY_SEARCH_APPLICATION_DIR,
        LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    // SAFETY: both calls take plain flags or a static wide string and have no
    // memory-safety preconditions.
    unsafe {
        SetDllDirectoryW(w!("")).map_err(|e| format!("SetDllDirectoryW failed: {e}"))?;
        SetDefaultDllDirectories(
            LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_APPLICATION_DIR,
        )
        .map_err(|e| format!("SetDefaultDllDirectories failed: {e}"))?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn harden() -> Result<(), String> {
    Ok(())
}
