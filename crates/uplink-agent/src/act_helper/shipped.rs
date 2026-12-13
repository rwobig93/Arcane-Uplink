//! The units and packaging the helper depends on, checked as text so a
//! packaging change that would leave the helper unreachable, or reachable by
//! anyone but the agent, fails here on every host.

const SOCKET: &str = include_str!("../../dist/linux/arcane-uplink-act.socket");
const SERVICE: &str = include_str!("../../dist/linux/arcane-uplink-act@.service");
const POLICY: &str = include_str!("../../dist/linux/dev.arcaneuplink.policy");
const APP_MANIFEST: &str = include_str!("../../../uplink-app/Cargo.toml");
const TARBALL: &str = include_str!("../../../../packaging/linux/tarball/build-agent-tarball.sh");
const TARBALL_INSTALL: &str = include_str!("../../../../packaging/linux/tarball/install.sh");
const TARBALL_UNINSTALL: &str = include_str!("../../../../packaging/linux/tarball/uninstall.sh");

const UNITS: [&str; 2] = ["arcane-uplink-act.socket", "arcane-uplink-act@.service"];

fn values<'a>(unit: &'a str, key: &str) -> Vec<&'a str> {
    unit.lines()
        .filter_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .map(str::trim_end)
        .collect()
}

#[test]
fn only_the_agent_account_can_open_the_socket() {
    assert_eq!(
        values(SOCKET, "ListenStream"),
        [super::protocol::SOCKET_PATH]
    );
    assert_eq!(values(SOCKET, "SocketUser"), ["arcane-uplink"]);
    assert_eq!(values(SOCKET, "SocketMode"), ["0600"]);
    assert_eq!(values(SOCKET, "Accept"), ["yes"]);
}

#[test]
fn the_helper_runs_sandboxed_with_a_minimal_capability_set() {
    assert_eq!(
        values(SERVICE, "ExecStart"),
        ["/usr/bin/uplink-agent act-helper"]
    );
    assert_eq!(values(SERVICE, "StandardInput"), ["socket"]);
    assert_eq!(values(SERVICE, "StandardOutput"), ["socket"]);
    assert_eq!(
        values(SERVICE, "CapabilityBoundingSet"),
        ["CAP_KILL CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_SYS_PTRACE"]
    );
    for (key, value) in [
        ("NoNewPrivileges", "yes"),
        ("ProtectSystem", "full"),
        ("RestrictAddressFamilies", "AF_UNIX"),
        ("PrivateNetwork", "yes"),
    ] {
        assert_eq!(values(SERVICE, key), [value], "{key}");
    }
    // Deleting user files in /home and the real /tmp is the point.
    assert!(values(SERVICE, "ProtectHome").is_empty());
    assert!(values(SERVICE, "PrivateTmp").is_empty());
    assert!(values(SERVICE, "User").is_empty());
}

#[test]
fn the_deb_the_rpm_and_the_tarball_ship_both_units() {
    let manifest: toml::Table = toml::from_str(APP_MANIFEST).unwrap();
    let metadata = &manifest["package"]["metadata"];
    let deb = metadata["packager"]["deb"]["files"].as_table().unwrap();
    let rpm = metadata["generate-rpm"]["assets"].as_array().unwrap();
    for unit in UNITS {
        let source = format!("../../crates/uplink-agent/dist/linux/{unit}");
        let dest = format!("/usr/lib/systemd/system/{unit}");
        assert_eq!(
            deb.get(&source).and_then(|d| d.as_str()),
            Some(dest.as_str()),
            "deb {unit}"
        );
        assert!(
            rpm.iter()
                .any(|asset| asset["source"].as_str() == Some(&source)
                    && asset["dest"].as_str() == Some(&dest)),
            "rpm {unit}"
        );
        assert!(
            TARBALL.contains(&format!("dist/linux/{unit}")),
            "tarball {unit}"
        );
        assert!(TARBALL_INSTALL.contains(unit), "install.sh {unit}");
        assert!(TARBALL_UNINSTALL.contains(unit), "uninstall.sh {unit}");
    }
}

#[test]
fn the_agent_account_may_ask_polkit_about_act_and_inspect() {
    for action in ["dev.arcaneuplink.act", "dev.arcaneuplink.inspect"] {
        let start = POLICY
            .find(&format!("<action id=\"{action}\">"))
            .unwrap_or_else(|| panic!("{action} missing"));
        let body = &POLICY[start..start + POLICY[start..].find("</action>").unwrap()];
        assert!(
            body.contains(
                "<annotate key=\"org.freedesktop.policykit.owner\">unix-user:arcane-uplink</annotate>"
            ),
            "{action}"
        );
    }
}
