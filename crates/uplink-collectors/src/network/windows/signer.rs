//! Optional Authenticode signer lookup (`WinVerifyTrust`), cached per image
//! path. Comparatively expensive, so it only runs from the attribution step
//! on a blocking thread, never on the ETW callback path.
//!
//! Only the file's embedded Authenticode signature is verified (no catalog
//! lookup): binaries signed solely through a catalog report no signer.
//! Revocation checks are
//! off and URL retrieval is cache-only so verification never hits the
//! network.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE};
use windows::Win32::Security::WinTrust::{
    WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData,
    WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UICONTEXT_EXECUTE, WTD_UI_NONE,
};

/// Case-insensitive path -> signer cache (negative results cached too).
#[derive(Debug, Default)]
pub struct SignerCache {
    entries: HashMap<String, Option<String>>,
}

impl SignerCache {
    pub const MAX_ENTRIES: usize = 4_096;

    /// Cached signer for `exe_path`, calling `verify` only on a miss.
    pub fn get_or_verify(
        &mut self,
        exe_path: &str,
        verify: impl FnOnce(&str) -> Option<String>,
    ) -> Option<String> {
        let key = exe_path.to_ascii_lowercase();
        if let Some(hit) = self.entries.get(&key) {
            return hit.clone();
        }
        let signer = verify(exe_path);
        if self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.clear();
        }
        self.entries.insert(key, signer.clone());
        signer
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Subject display name of the leaf signing certificate when the file has a
/// valid embedded Authenticode signature, otherwise `None`.
pub fn authenticode_signer(exe_path: &str) -> Option<String> {
    let wide: Vec<u16> = exe_path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        pPolicyCallbackData: std::ptr::null_mut(),
        pSIPClientData: std::ptr::null_mut(),
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        hWVTStateData: HANDLE::default(),
        pwszURLReference: PWSTR::null(),
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        dwUIContext: WTD_UICONTEXT_EXECUTE,
        pSignatureSettings: std::ptr::null_mut(),
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let data_ptr = std::ptr::addr_of_mut!(data).cast::<c_void>();

    // SAFETY: `data`, `file` and `wide` outlive both calls; the state handle
    // opened by VERIFY is released by the CLOSE call below.
    unsafe {
        let status = WinVerifyTrust(HWND::default(), &mut action, data_ptr);
        let signer = if status == 0 {
            signer_name(data.hWVTStateData)
        } else {
            None
        };
        (*data_ptr.cast::<WINTRUST_DATA>()).dwStateAction = WTD_STATEACTION_CLOSE;
        let _ = WinVerifyTrust(HWND::default(), &mut action, data_ptr);
        signer
    }
}

/// # Safety
/// `state` must be a live `hWVTStateData` from a successful VERIFY call.
unsafe fn signer_name(state: HANDLE) -> Option<String> {
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
        if signer.is_null() {
            return None;
        }
        let cert = WTHelperGetProvCertFromChain(signer, 0);
        if cert.is_null() || (*cert).pCert.is_null() {
            return None;
        }
        let mut name = [0u16; 512];
        let len = CertGetNameStringW(
            (*cert).pCert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            None,
            Some(&mut name),
        ) as usize;
        // `len` includes the terminating NUL; 1 means an empty name.
        (len > 1).then(|| String::from_utf16_lossy(&name[..len - 1]))
    }
}
