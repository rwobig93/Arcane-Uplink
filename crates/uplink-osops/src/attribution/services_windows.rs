//! Windows services and drivers from
//! `HKLM\SYSTEM\CurrentControlSet\Services`, readable without elevation.

use std::path::Path;

use windows::core::HSTRING;
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows_registry::{Key, LOCAL_MACHINE};

use super::services::{parse_image_path, ServiceKind, ServiceLocation, ServiceLocations};

const SERVICES_KEY: &str = r"SYSTEM\CurrentControlSet\Services";
const WIN32_SERVICE_TYPES: u32 = 0x30;
const DRIVER_TYPES: u32 = 0x3;

pub(super) fn load() -> ServiceLocations {
    let services = match LOCAL_MACHINE.open(SERVICES_KEY) {
        Ok(key) => key,
        Err(error) => {
            return ServiceLocations {
                error: Some(format!("Windows services could not be listed: {error}")),
                ..ServiceLocations::default()
            }
        }
    };
    let names: Vec<String> = match services.keys() {
        Ok(keys) => keys.collect(),
        Err(error) => {
            return ServiceLocations {
                error: Some(format!("Windows services could not be listed: {error}")),
                ..ServiceLocations::default()
            }
        }
    };
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exists = |path: &str| Path::new(path).is_file();
    let mut found = Vec::with_capacity(names.len());
    for name in names {
        let Ok(key) = services.open(&name) else {
            continue;
        };
        if let Some(location) = read_service(&key, name, &system_root, &exists) {
            found.push(location);
        }
    }
    ServiceLocations {
        services: found,
        partial: false,
        error: None,
    }
}

fn read_service(
    key: &Key,
    name: String,
    system_root: &str,
    exists: &dyn Fn(&str) -> bool,
) -> Option<ServiceLocation> {
    let service_type = key.get_u32("Type").ok()?;
    let kind = if service_type & WIN32_SERVICE_TYPES != 0 {
        ServiceKind::Service
    } else if service_type & DRIVER_TYPES != 0 {
        ServiceKind::Driver
    } else {
        return None;
    };
    let mut binary = key
        .get_string("ImagePath")
        .ok()
        .and_then(|raw| parse_image_path(&raw, system_root, exists));
    let shared_host = binary
        .as_deref()
        .is_some_and(|path| path.to_ascii_lowercase().ends_with(r"\svchost.exe"));
    if shared_host {
        if let Some(dll) = key
            .open("Parameters")
            .and_then(|parameters| parameters.get_string("ServiceDll"))
            .ok()
            .and_then(|raw| parse_image_path(&format!("\"{raw}\""), system_root, exists))
        {
            binary = Some(dll);
        }
    }
    let display_name = key
        .get_string("DisplayName")
        .ok()
        .and_then(|raw| resolve_display_name(&raw))
        .unwrap_or_else(|| name.clone());
    Some(ServiceLocation {
        name,
        display_name,
        binary,
        data_dirs: Vec::new(),
        kind,
    })
}

/// Resolves `@file.dll,-123` resource references; plain names pass through.
fn resolve_display_name(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw.starts_with('@') {
        return Some(raw.to_string());
    }
    let mut buffer = [0u16; 512];
    // SAFETY: `HSTRING` is a valid NUL-terminated source; the buffer length
    // is passed by the binding.
    unsafe { SHLoadIndirectString(&HSTRING::from(raw), &mut buffer, None) }.ok()?;
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    let name = String::from_utf16_lossy(&buffer[..len]);
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_local_machine_lists_services_and_drivers() {
        let loaded = load();
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        assert!(loaded
            .services
            .iter()
            .any(|s| s.kind == ServiceKind::Service));
        assert!(loaded
            .services
            .iter()
            .any(|s| s.kind == ServiceKind::Driver));
        let event_log = loaded
            .services
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case("EventLog"))
            .expect("EventLog service");
        assert!(!event_log.display_name.starts_with('@'));
        assert!(event_log
            .binary
            .as_deref()
            .is_some_and(|b| b.to_ascii_lowercase().ends_with("wevtsvc.dll")));
    }
}
