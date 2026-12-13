//! Windows Update, service control manager and Windows Installer error codes.
//!
//! Sources: Microsoft Learn "Windows Update error code list by component" (update HRESULTs,
//! including `0x80070020` and `0x80070422`), "System Error Codes" 1000-1299 (service control
//! manager) and 1300-1699 (Windows Installer return values) for names and meanings, and the
//! Microsoft Learn troubleshooting for `0x800f0922` (`CBS_E_INSTALLERS_FAILED`) and
//! `0x80073d02` (`ERROR_PACKAGES_IN_USE`, "resources it modifies are currently in use").
//! `1722` is a Windows Installer message number (no `ERROR_*` name) from "Windows Installer
//! Error Messages". The explanations and steps are advice, not Microsoft wording.

use super::{find, CodeEntry};

/// HRESULT values reported with failed updates.
pub static UPDATE_ERRORS: &[CodeEntry] = &[
    CodeEntry { code: 0x8007_0002, name: Some("ERROR_FILE_NOT_FOUND"), headline: "A file the update needs was not found", explanation: "The installer could not find a file or folder. Damaged update components or a cleaned-up download cache are typical causes.", steps: &["Run the Windows Update troubleshooter", "Run DISM /Online /Cleanup-Image /RestoreHealth, then sfc /scannow", "Retry the update"] },
    CodeEntry { code: 0x8007_0005, name: Some("E_ACCESSDENIED"), headline: "Windows was denied access while installing", explanation: "A permission problem or security software blocked a file, folder or registry key the update needed.", steps: &["Pause third-party security software and retry", "Restart and retry the update", "Run sfc /scannow"] },
    CodeEntry { code: 0x8007_0020, name: Some("ERROR_SHARING_VIOLATION"), headline: "A file the update needed was in use", explanation: "The installer could not access a file because it is already in use. This can occur when it tries to replace a file that an antivirus, antimalware or backup program is scanning.", steps: &["Close other programs and pause scanning or backup software", "Restart and retry the update"] },
    CodeEntry { code: 0x8007_0422, name: Some("ERROR_SERVICE_DISABLED"), headline: "The Windows Update service is not running", explanation: "The Windows Update service stopped working, is not running or is disabled, so updates cannot be installed.", steps: &["Open Services and set Windows Update to Manual or Automatic and start it", "Retry the update"] },
    CodeEntry { code: 0x8007_3D02, name: Some("ERROR_PACKAGES_IN_USE"), headline: "The app package could not be installed because it is in use", explanation: "Resources the package changes are in use, usually because the app is still running.", steps: &["Close the app and anything using it, then retry", "Restart the computer and retry the update"] },
    CodeEntry { code: 0x800F_0922, name: Some("CBS_E_INSTALLERS_FAILED"), headline: "A step inside the update did not complete", explanation: "One of the installer operations of the update package failed and Windows rolled the update back. The cause differs between computers; the servicing log names the failing component.", steps: &["Read C:\\Windows\\Logs\\CBS\\CBS.log around the failure time to find the failing component", "Run DISM /Online /Cleanup-Image /RestoreHealth, then sfc /scannow and retry", "Download the update (KB number) from the Microsoft Update Catalog and install it manually"] },
    CodeEntry { code: 0x8024_0034, name: Some("WU_E_DOWNLOAD_FAILED"), headline: "The update failed to download", explanation: "The download did not complete, which points to network, proxy or disk space trouble.", steps: &["Check the internet connection and proxy settings", "Free disk space and retry", "Reset the Windows Update components"] },
    CodeEntry { code: 0x8024_0FFF, name: Some("WU_E_UNEXPECTED"), headline: "Windows Update failed for an unspecified reason", explanation: "Windows Update reports an operation failed for reasons no other error code covers.", steps: &["Run the Windows Update troubleshooter", "Restart and retry", "Search for the update (KB number) in the Microsoft Update Catalog and install it manually"] },
];

/// Win32 error numbers reported with failed or stopped services.
pub static SERVICE_ERRORS: &[CodeEntry] = &[
    CodeEntry { code: 1053, name: Some("ERROR_SERVICE_REQUEST_TIMEOUT"), headline: "The service did not start or respond in time", explanation: "The service control manager waited for the service to report it was running and gave up. Slow startup, a hung dependency or a crash during initialisation are typical.", steps: &["Restart the service and watch whether it stays up", "Check the service's own log for startup errors", "Update or repair the software the service belongs to"] },
    CodeEntry { code: 1058, name: Some("ERROR_SERVICE_DISABLED"), headline: "The service is disabled", explanation: "The service cannot start because its startup type is Disabled or all devices that use it are disabled.", steps: &["Open Services and set the startup type to Manual or Automatic", "Start the service"] },
    CodeEntry { code: 1067, name: Some("ERROR_PROCESS_ABORTED"), headline: "The service process ended unexpectedly", explanation: "The service stopped without a clean shutdown, so the program inside it probably crashed.", steps: &["Look for a matching application crash record around the same time", "Update or repair the software the service belongs to"] },
    CodeEntry { code: 1068, name: Some("ERROR_SERVICE_DEPENDENCY_FAIL"), headline: "A service this one depends on failed", explanation: "A required service or group did not start, so this service could not start either.", steps: &["Open the service's Dependencies tab and start each one", "Check the dependency's own error in the event log"] },
    CodeEntry { code: 1069, name: Some("ERROR_SERVICE_LOGON_FAILED"), headline: "The service could not sign in with its account", explanation: "The account or password the service runs as is wrong, expired or lacks the Log on as a service right.", steps: &["Re-enter the account and password on the service's Log On tab", "Check the account is not locked or expired and has the Log on as a service right"] },
];

/// Windows Installer error numbers (`msiexec` result codes).
pub static INSTALLER_ERRORS: &[CodeEntry] = &[
    CodeEntry { code: 1603, name: Some("ERROR_INSTALL_FAILURE"), headline: "The installation failed with a fatal error", explanation: "A generic Windows Installer failure. The installer log names the actual step that failed.", steps: &["Run the installer with logging (msiexec /i package.msi /l*v install.log) and search the log for 'return value 3'", "Close programs that may lock files and retry as administrator", "Remove leftovers of an earlier version first"] },
    CodeEntry { code: 1618, name: Some("ERROR_INSTALL_ALREADY_RUNNING"), headline: "Another installation was already in progress", explanation: "Windows Installer runs one installation at a time.", steps: &["Wait for the other installation or update to finish", "Restart the computer and retry"] },
    CodeEntry { code: 1620, name: Some("ERROR_INSTALL_PACKAGE_INVALID"), headline: "The installer package could not be opened", explanation: "Windows Installer could not open the package, which is usually damaged, incomplete or not a valid installer package.", steps: &["Download the installer again", "Run it from a local folder rather than a network share"] },
    CodeEntry { code: 1625, name: Some("ERROR_INSTALL_PACKAGE_REJECTED"), headline: "System policy forbids this installation", explanation: "A software restriction or Windows Installer policy blocks the package.", steps: &["Ask the administrator whether the package is allowed by policy", "Check Group Policy under Windows Installer settings"] },
    CodeEntry { code: 1638, name: Some("ERROR_PRODUCT_VERSION"), headline: "Another version of the product is already installed", explanation: "The installer will not continue while a different version of the same product is present.", steps: &["Uninstall the existing version, then install again", "Look for an upgrade package of the product instead"] },
    CodeEntry { code: 1722, name: None, headline: "A program run as part of the setup did not finish as expected", explanation: "A custom action of the installer failed. The package or one of its helper programs is likely faulty or blocked.", steps: &["Run the installer with logging and look for the failing custom action", "Contact the software vendor with the log"] },
];

pub fn update_error(code: u32) -> Option<&'static CodeEntry> {
    find(UPDATE_ERRORS, code)
}

pub fn service_error(code: u32) -> Option<&'static CodeEntry> {
    find(SERVICE_ERRORS, code)
}

pub fn installer_error(code: u32) -> Option<&'static CodeEntry> {
    find(INSTALLER_ERRORS, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_are_sound() {
        super::super::assert_table_is_sound("update", UPDATE_ERRORS);
        super::super::assert_table_is_sound("service", SERVICE_ERRORS);
        super::super::assert_table_is_sound("installer", INSTALLER_ERRORS);
    }

    #[test]
    fn known_codes_resolve() {
        assert_eq!(
            update_error(0x8007_3D02).unwrap().name,
            Some("ERROR_PACKAGES_IN_USE")
        );
        assert_eq!(
            service_error(1053).unwrap().name,
            Some("ERROR_SERVICE_REQUEST_TIMEOUT")
        );
        assert!(installer_error(1).is_none());
    }
}
