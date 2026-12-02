use uplink_proto::installs::ReliabilityKind;

pub fn reliability_kind_label(kind: ReliabilityKind) -> &'static str {
    match kind {
        ReliabilityKind::Crash => "Crash",
        ReliabilityKind::Hang => "Hang",
        ReliabilityKind::InstallFailure => "Install failure",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const ALL: [ReliabilityKind; 3] = [
        ReliabilityKind::Crash,
        ReliabilityKind::Hang,
        ReliabilityKind::InstallFailure,
    ];

    #[test]
    fn every_kind_has_a_non_empty_label() {
        for kind in ALL {
            assert!(!reliability_kind_label(kind).is_empty());
        }
    }

    #[test]
    fn labels_are_distinct() {
        let labels: HashSet<_> = ALL.into_iter().map(reliability_kind_label).collect();
        assert_eq!(labels.len(), 3);
    }
}
