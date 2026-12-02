/// Operating system reduced-motion preference; `None` when it cannot be read.
pub fn system_prefers_reduced_motion() -> Option<bool> {
    imp::query()
}

#[cfg(windows)]
mod imp {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    pub fn query() -> Option<bool> {
        let mut enabled: i32 = 1;
        // SAFETY: the pointer refers to a live BOOL-sized local for the call.
        unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some(std::ptr::from_mut(&mut enabled).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .ok()?;
        Some(enabled == 0)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::process::Command;

    pub fn query() -> Option<bool> {
        let out = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "enable-animations"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        match String::from_utf8_lossy(&out.stdout).trim() {
            "true" => Some(false),
            "false" => Some(true),
            _ => None,
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn query() -> Option<bool> {
        None
    }
}
