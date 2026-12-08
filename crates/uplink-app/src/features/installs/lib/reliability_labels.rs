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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const ALL: [ReliabilityKind; 10] = RELIABILITY_KINDS;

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
