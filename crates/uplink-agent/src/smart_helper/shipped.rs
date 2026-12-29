//! The units the disk health helper depends on, checked as text so a change
//! that opens the socket to others, drops a protection or gives the agent
//! itself access to disks fails here on every host.

use crate::act_helper::shipped::values;

const SOCKET: &str = include_str!("../../dist/linux/arcane-uplink-smart.socket");
const SERVICE: &str = include_str!("../../dist/linux/arcane-uplink-smart@.service");
const ACT_SERVICE: &str = include_str!("../../dist/linux/arcane-uplink-act@.service");
const AGENT_SERVICE: &str = include_str!("../../dist/linux/arcane-uplink-agent.service");
const APP_MANIFEST: &str = include_str!("../../../uplink-app/Cargo.toml");
const BUILD_PACKAGES: &str = include_str!("../../../../packaging/linux/build-packages.sh");
const TARBALL_INSTALL: &str = include_str!("../../../../packaging/linux/tarball/install.sh");

#[test]
fn only_the_agent_account_can_open_the_socket() {
    let path = "/run/arcane-uplink-smart.sock";
    #[cfg(target_os = "linux")]
    assert_eq!(
        path,
        uplink_collectors::resources::linux::smart::SOCKET_PATH
    );
    for (key, value) in [
        ("ListenStream", path),
        ("SocketUser", "arcane-uplink"),
        ("SocketGroup", "arcane-uplink"),
        ("SocketMode", "0600"),
        ("Accept", "yes"),
        ("MaxConnections", "1"),
    ] {
        assert_eq!(values(SOCKET, key), [value], "{key}");
    }
}

#[test]
fn the_helper_gets_two_capabilities_and_reads_disks_only() {
    for (key, value) in [
        ("ExecStart", "/usr/bin/uplink-agent smart-helper"),
        ("StandardInput", "socket"),
        ("StandardOutput", "socket"),
        ("CapabilityBoundingSet", "CAP_SYS_RAWIO CAP_SYS_ADMIN"),
        ("DevicePolicy", "closed"),
        ("ProtectSystem", "strict"),
        ("ProtectHome", "yes"),
        ("PrivateTmp", "yes"),
        ("RuntimeMaxSec", "2min"),
    ] {
        assert_eq!(values(SERVICE, key), [value], "{key}");
    }
    assert_eq!(
        values(SERVICE, "DeviceAllow"),
        ["block-sd r", "block-blkext r"]
    );
    // PrivateDevices= hides the disks and drops CAP_SYS_RAWIO.
    for key in ["User", "AmbientCapabilities", "PrivateDevices"] {
        assert!(values(SERVICE, key).is_empty(), "{key}");
    }
}

#[test]
fn the_helper_keeps_every_protection_of_the_action_helper() {
    for key in [
        "NoNewPrivileges",
        "UMask",
        "ProtectKernelTunables",
        "ProtectKernelModules",
        "ProtectKernelLogs",
        "ProtectControlGroups",
        "ProtectClock",
        "ProtectHostname",
        "RestrictNamespaces",
        "RestrictRealtime",
        "RestrictSUIDSGID",
        "LockPersonality",
        "MemoryDenyWriteExecute",
        "SystemCallArchitectures",
        "SystemCallFilter",
        "SystemCallErrorNumber",
        "RestrictAddressFamilies",
        "PrivateNetwork",
    ] {
        let kept = values(ACT_SERVICE, key);
        assert_eq!(kept.len(), 1, "{key}");
        assert_eq!(values(SERVICE, key), kept, "{key}");
    }
}

#[test]
fn the_agent_itself_gets_no_access_to_disks() {
    let capabilities = ["CAP_BPF CAP_PERFMON CAP_NET_RAW CAP_NET_ADMIN"];
    for (key, value) in [
        ("AmbientCapabilities", capabilities),
        ("CapabilityBoundingSet", capabilities),
        ("PrivateDevices", ["yes"]),
        ("DeviceAllow", [""]),
        ("NoNewPrivileges", ["yes"]),
    ] {
        assert_eq!(values(AGENT_SERVICE, key), value, "{key}");
    }
    assert!(values(AGENT_SERVICE, "DevicePolicy").is_empty());
}

#[test]
fn both_packages_recommend_smartctl() {
    let manifest: toml::Table = toml::from_str(APP_MANIFEST).unwrap();
    let rpm = &manifest["package"]["metadata"]["generate-rpm"];
    assert_eq!(rpm["recommends"]["smartmontools"].as_str(), Some("*"));
    assert!(BUILD_PACKAGES.contains("/^Depends: /a Recommends: smartmontools"));
}

#[test]
fn the_tarball_points_each_helper_at_the_installed_binary() {
    for helper in ["act", "smart"] {
        assert!(
            TARBALL_INSTALL.contains(&format!("$prefix/bin/uplink-agent {helper}-helper")),
            "{helper}"
        );
    }
}
