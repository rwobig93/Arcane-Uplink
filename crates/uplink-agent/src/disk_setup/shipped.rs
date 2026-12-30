//! The unit, polkit rule and packaging the setup depends on, checked as text
//! so a change that gives the agent more than the start of this unit, or lets
//! something end a running package manager, fails here on every host.

use super::{HELPER_SOCKET, PACKAGE, SETUP_UNIT};
use crate::act_helper::shipped::values;

const SERVICE: &str = include_str!("../../dist/linux/arcane-uplink-disk-setup.service");
const UPDATE: &str = include_str!("../../dist/linux/arcane-uplink-update.service");
const RULES: &str = include_str!("../../dist/linux/50-arcane-uplink.rules");
const APP_MANIFEST: &str = include_str!("../../../uplink-app/Cargo.toml");
const BUILD_PACKAGES: &str = include_str!("../../../../packaging/linux/build-packages.sh");

#[test]
fn the_unit_runs_one_fixed_command_and_reads_nothing_else() {
    assert_eq!(
        values(SERVICE, "ExecStart"),
        ["/usr/bin/uplink-agent disk-setup-helper"]
    );
    assert_eq!(values(SERVICE, "Type"), ["oneshot"]);
    for key in [
        "User",
        "EnvironmentFile",
        "PassEnvironment",
        "StandardInput",
        "WantedBy",
    ] {
        assert!(values(SERVICE, key).is_empty(), "{key}");
    }
}

#[test]
fn nothing_ends_a_running_package_manager() {
    for key in ["TimeoutStartSec", "KillSignal", "TimeoutStopSec"] {
        let kept = values(UPDATE, key);
        assert_eq!(kept.len(), 1, "{key}");
        assert_eq!(values(SERVICE, key), kept, "{key}");
    }
    assert_eq!(values(SERVICE, "TimeoutStartSec"), ["infinity"]);
    assert_eq!(values(SERVICE, "KillSignal"), ["SIGCONT"]);
    for key in ["RuntimeMaxSec", "KillMode"] {
        assert!(values(SERVICE, key).is_empty(), "{key}");
    }
}

#[test]
fn polkit_names_the_unit_the_agent_starts() {
    assert!(RULES.contains(&format!("\"{SETUP_UNIT}\"")));
}

#[test]
fn both_packages_only_suggest_smartctl() {
    let manifest: toml::Table = toml::from_str(APP_MANIFEST).unwrap();
    let rpm = &manifest["package"]["metadata"]["generate-rpm"];
    assert_eq!(rpm["suggests"][PACKAGE].as_str(), Some("*"));
    assert!(rpm.get("recommends").is_none());
    assert!(BUILD_PACKAGES.contains(&format!("/^Depends: /a Suggests: {PACKAGE}")));
    assert!(!BUILD_PACKAGES.contains("Recommends:"));
}

#[test]
fn the_socket_it_turns_on_is_the_helpers() {
    assert_eq!(HELPER_SOCKET, "arcane-uplink-smart.socket");
}
