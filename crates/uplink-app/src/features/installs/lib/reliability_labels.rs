use uplink_proto::installs::ReliabilityKind;

/// Every kind, in the order filter chips list them.
pub const RELIABILITY_KINDS: [ReliabilityKind; 10] = [
    ReliabilityKind::Crash,
    ReliabilityKind::Hang,
    ReliabilityKind::InstallFailure,
    ReliabilityKind::SystemCrash,
    ReliabilityKind::UnexpectedShutdown,
    ReliabilityKind::ServiceFailure,
    ReliabilityKind::UpdateFailure,
    ReliabilityKind::OutOfMemory,
    ReliabilityKind::HardwareError,
    ReliabilityKind::DiskError,
];

pub fn reliability_kind_label(kind: ReliabilityKind) -> &'static str {
    match kind {
        ReliabilityKind::Crash => "Crash",
        ReliabilityKind::Hang => "Hang",
        ReliabilityKind::InstallFailure => "Install failure",
        ReliabilityKind::SystemCrash => "System crash",
        ReliabilityKind::UnexpectedShutdown => "Unexpected shutdown",
        ReliabilityKind::ServiceFailure => "Service failure",
        ReliabilityKind::UpdateFailure => "Update failure",
        ReliabilityKind::OutOfMemory => "Out of memory",
        ReliabilityKind::HardwareError => "Hardware error",
        ReliabilityKind::DiskError => "Disk error",
    }
}

/// A plain-language explanation of what a record of this kind means.
pub fn reliability_kind_hint(kind: ReliabilityKind) -> &'static str {
    match kind {
        ReliabilityKind::Crash => {
            "The application stopped unexpectedly. The exception or signal and the faulting module below usually point to the cause"
        }
        ReliabilityKind::Hang => {
            "The application stopped responding and was closed or had to be ended"
        }
        ReliabilityKind::InstallFailure => {
            "An installation or update of this application did not complete"
        }
        ReliabilityKind::SystemCrash => {
            "The system stopped with a fatal error and restarted; the bugcheck code below identifies the stop reason"
        }
        ReliabilityKind::UnexpectedShutdown => {
            "The system restarted without a clean shutdown, for example after a power loss, a freeze or a forced power off"
        }
        ReliabilityKind::ServiceFailure => {
            "A background service stopped, failed to start or did not respond in time"
        }
        ReliabilityKind::UpdateFailure => "A system update could not be installed",
        ReliabilityKind::OutOfMemory => {
            "The system ran low on memory and ended or refused work to recover"
        }
        ReliabilityKind::HardwareError => {
            "The hardware reported an error. Corrected errors were fixed by the hardware; fatal errors usually end in a restart"
        }
        ReliabilityKind::DiskError => {
            "A problem was reported while reading or writing a disk or file system"
        }
    }
}

/// Suggested actions for kinds that point at hardware, `None` for the rest.
pub fn reliability_kind_next_steps(kind: ReliabilityKind) -> Option<&'static str> {
    match kind {
        ReliabilityKind::HardwareError => Some(
            "Check the component named above (for example update chipset or device drivers, reseat the device, run the manufacturer's hardware diagnostics)",
        ),
        ReliabilityKind::DiskError => Some(
            "Back up important data, check the drive's SMART health, run chkdsk on the volume, check cables and the storage controller",
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const ALL: [ReliabilityKind; 10] = RELIABILITY_KINDS;

    #[test]
    fn every_kind_has_a_non_empty_hint() {
        for kind in ALL {
            assert!(!reliability_kind_hint(kind).is_empty());
        }
    }

    #[test]
    fn only_hardware_kinds_have_next_steps() {
        for kind in ALL {
            let expected = matches!(
                kind,
                ReliabilityKind::HardwareError | ReliabilityKind::DiskError
            );
            assert_eq!(reliability_kind_next_steps(kind).is_some(), expected);
        }
    }

    #[test]
    fn every_kind_has_a_non_empty_label() {
        for kind in ALL {
            assert!(!reliability_kind_label(kind).is_empty());
        }
    }

    #[test]
    fn labels_are_distinct() {
        let labels: HashSet<_> = ALL.into_iter().map(reliability_kind_label).collect();
        assert_eq!(labels.len(), ALL.len());
    }
}
