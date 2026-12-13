//! systemd units through `systemctl show`, which any user may run.

use std::process::{Command, Stdio};
use std::time::Duration;

use super::services::{collect_units, ServiceLocations, UNIT_PROPERTIES};

pub(super) fn load(timeout: Duration) -> ServiceLocations {
    let child = Command::new("systemctl")
        .args([
            "show",
            "--no-pager",
            "--property",
            UNIT_PROPERTIES,
            "*.service",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            return ServiceLocations {
                error: Some(format!("systemd services could not be listed: {error}")),
                ..ServiceLocations::default()
            }
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return ServiceLocations {
            error: Some("systemd services could not be listed".into()),
            ..ServiceLocations::default()
        };
    };
    let (services, partial) = collect_units(stdout, timeout);
    if partial {
        let _ = child.kill();
    }
    let _ = child.wait();
    ServiceLocations {
        services,
        partial,
        error: None,
    }
}
