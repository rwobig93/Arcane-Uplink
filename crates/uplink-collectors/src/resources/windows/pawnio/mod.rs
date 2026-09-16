//! Windows CPU temperatures via PawnIO (item 5-1).
//!
//! Windows has no user-mode API for CPU die temperatures; PawnIO is a signed,
//! non-blocklisted kernel driver that executes signed Pawn modules. Arcane
//! Uplink never uses WinRing0 or any blocklisted driver.
//!
//! For the licensing boundary (why an MIT-licensed agent may talk to a
//! GPL-2.0 driver, and what is and is not shipped), see
//! `docs/pawnio-licensing.md`.
//!
//! Every absence (no PawnIO, driver stopped, module missing, unsupported CPU,
//! no privilege) is a [`PawnIoStatus`] value, never an error.

mod affinity;
mod amd;
mod cpu;
mod detect;
mod device;
mod intel;
mod source;

pub use detect::{
    default_modules_dir, installed_version, PAWNIO_INSTALLER_URL, PAWNIO_MODULES_URL,
};
pub use source::{PawnIoConfig, PawnIoStatus, PawnIoTemperatureSource};

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs PawnIO installed, the matching module in the modules dir and an
    /// elevated process (the device ACL only admits administrators/SYSTEM).
    #[test]
    #[ignore = "requires PawnIO driver, upstream module and elevation"]
    fn live_probe_reads_plausible_cpu_temperatures() {
        let mut source = PawnIoTemperatureSource::probe(&PawnIoConfig::default());
        assert!(
            source.temperatures_available(),
            "status: {}",
            source.status().reason()
        );
        let readings = source.sample();
        assert!(!readings.is_empty());
        for reading in readings {
            assert!(
                (0.0..=125.0).contains(&reading.celsius),
                "{} = {}",
                reading.label,
                reading.celsius
            );
        }
    }
}
