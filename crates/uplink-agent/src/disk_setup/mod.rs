//! The disk health setup: installs `smartctl` (package `smartmontools`) and
//! turns the disk health helper's socket on, whichever is missing.
//!
//! The agent ([`control`]) works out what is missing and may only start
//! [`SETUP_UNIT`], a root oneshot running `uplink-agent disk-setup-helper`.
//! That helper ([`helper`]) takes no arguments and reads nothing the agent
//! could write: it works out again what is missing ([`plan`]), and its
//! package, units and commands are constants. Its exit status is all the
//! agent learns from it.

#[cfg(target_os = "linux")]
pub mod control;
#[cfg(target_os = "linux")]
mod helper;
#[cfg(target_os = "linux")]
mod plan;
#[cfg(test)]
mod shipped;

/// The root oneshot the agent starts (`dist/linux/arcane-uplink-disk-setup.service`).
pub const SETUP_UNIT: &str = "arcane-uplink-disk-setup.service";
/// The disk health helper's socket.
pub const HELPER_SOCKET: &str = "arcane-uplink-smart.socket";
/// The only package the setup installs.
pub const PACKAGE: &str = "smartmontools";

/// Runs the setup once; returns the process exit status.
#[cfg(target_os = "linux")]
pub fn run_main() -> u8 {
    crate::act_helper::init_logging();
    let outcome = helper::run();
    tracing::info!(?outcome, "disk health setup ended");
    plan::exit_status(outcome)
}

#[cfg(not(target_os = "linux"))]
pub fn run_main() -> u8 {
    eprintln!("uplink-agent: disk-setup-helper is only available on Linux");
    crate::act_helper::EXIT_REFUSED
}
