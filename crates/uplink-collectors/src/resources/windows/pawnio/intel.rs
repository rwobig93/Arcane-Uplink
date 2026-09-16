//! Intel path: per-core `IA32_THERM_STATUS` and package
//! `IA32_PACKAGE_THERM_STATUS` via the upstream `IntelMSR.bin` module's
//! `ioctl_read_msr` (all three MSRs are on its read allowlist).

use std::collections::HashMap;

use uplink_proto::resources::TemperatureReading;

use super::affinity::{CorePinner, ProcessorAffinity};
use super::device::PawnIoTransport;
use crate::error::SourceError;

pub const INTEL_MSR_MODULE: &str = "IntelMSR.bin";
pub const IA32_THERM_STATUS: u64 = 0x19C;
pub const IA32_PACKAGE_THERM_STATUS: u64 = 0x1B1;
pub const MSR_TEMPERATURE_TARGET: u64 = 0x1A2;
/// Used when `MSR_TEMPERATURE_TARGET` is unreadable or zero.
pub const DEFAULT_TJMAX_C: f64 = 100.0;

/// TjMax from `MSR_TEMPERATURE_TARGET` bits 23:16.
pub fn decode_tjmax(raw: u64) -> Option<f64> {
    let target = (raw >> 16) & 0xFF;
    (target > 0).then_some(target as f64)
}

/// Temperature from a (package) thermal status MSR: bit 31 "reading valid",
/// bits 22:16 digital readout = degrees below TjMax.
pub fn decode_therm_status(raw: u64, tjmax_c: f64) -> Option<f64> {
    if raw & (1 << 31) == 0 {
        return None;
    }
    Some(tjmax_c - ((raw >> 16) & 0x7F) as f64)
}

fn read_msr<T: PawnIoTransport>(transport: &mut T, msr: u64) -> Result<u64, SourceError> {
    transport
        .execute("ioctl_read_msr", &[msr], 1)?
        .first()
        .copied()
        .ok_or_else(|| SourceError::Parse(format!("empty ioctl_read_msr response for {msr:#x}")))
}

pub struct IntelMsrReader<T, P> {
    transport: T,
    pinner: P,
    cores: Vec<ProcessorAffinity>,
    packages: Vec<ProcessorAffinity>,
    tjmax: HashMap<ProcessorAffinity, f64>,
}

impl<T: PawnIoTransport, P: CorePinner> IntelMsrReader<T, P> {
    /// `packages` should be empty when CPUID reports no package thermal
    /// management.
    pub fn new(
        transport: T,
        pinner: P,
        cores: Vec<ProcessorAffinity>,
        packages: Vec<ProcessorAffinity>,
    ) -> Self {
        Self {
            transport,
            pinner,
            cores,
            packages,
            tjmax: HashMap::new(),
        }
    }

    /// Per-core readings (`cpu/Core N`) then package readings
    /// (`cpu/Package N`); unreadable or invalid sensors are skipped.
    pub fn sample(&mut self) -> Vec<TemperatureReading> {
        let mut readings = Vec::with_capacity(self.cores.len() + self.packages.len());
        let targets: Vec<(String, ProcessorAffinity, u64)> = self
            .cores
            .iter()
            .enumerate()
            .map(|(i, a)| (format!("cpu/Core {i}"), *a, IA32_THERM_STATUS))
            .chain(
                self.packages
                    .iter()
                    .enumerate()
                    .map(|(i, a)| (format!("cpu/Package {i}"), *a, IA32_PACKAGE_THERM_STATUS)),
            )
            .collect();
        for (label, affinity, msr) in targets {
            match self.read_temperature(affinity, msr) {
                Ok(Some(celsius)) => readings.push(TemperatureReading { label, celsius }),
                Ok(None) => {}
                Err(err) => tracing::debug!(%label, %err, "PawnIO Intel MSR read failed"),
            }
        }
        readings
    }

    fn read_temperature(
        &mut self,
        affinity: ProcessorAffinity,
        msr: u64,
    ) -> Result<Option<f64>, SourceError> {
        let tjmax = self.tjmax_for(affinity);
        let raw = self.read_pinned(affinity, msr)?;
        Ok(decode_therm_status(raw, tjmax))
    }

    fn tjmax_for(&mut self, affinity: ProcessorAffinity) -> f64 {
        if let Some(tjmax) = self.tjmax.get(&affinity) {
            return *tjmax;
        }
        let tjmax = self
            .read_pinned(affinity, MSR_TEMPERATURE_TARGET)
            .ok()
            .and_then(decode_tjmax)
            .unwrap_or(DEFAULT_TJMAX_C);
        self.tjmax.insert(affinity, tjmax);
        tjmax
    }

    fn read_pinned(&mut self, affinity: ProcessorAffinity, msr: u64) -> Result<u64, SourceError> {
        let transport = &mut self.transport;
        self.pinner
            .run_pinned(affinity, || read_msr(transport, msr))?
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn decodes_tjmax() {
        assert_eq!(decode_tjmax(0x0064_0000), Some(100.0));
        assert_eq!(decode_tjmax(0x0869_1400), Some(105.0));
        assert_eq!(decode_tjmax(0), None);
    }

    #[test]
    fn decodes_thermal_status_readout() {
        // Valid bit set, readout 0x26 (38) below TjMax 100 -> 62 C.
        assert_eq!(decode_therm_status(0x8826_0000, 100.0), Some(62.0));
        // Readout 0 = at TjMax.
        assert_eq!(decode_therm_status(0x8800_0000, 105.0), Some(105.0));
        // Log/status bits in the low byte do not affect the readout.
        assert_eq!(decode_therm_status(0x8840_0AAA, 100.0), Some(36.0));
        // Reading-valid bit clear.
        assert_eq!(decode_therm_status(0x0826_0000, 100.0), None);
    }

    /// Records the currently pinned processor so the fake transport can
    /// answer per-core like the real MSR.
    #[derive(Clone)]
    struct FakePinner(Rc<Cell<Option<ProcessorAffinity>>>);

    impl CorePinner for FakePinner {
        fn run_pinned<R>(
            &self,
            affinity: ProcessorAffinity,
            work: impl FnOnce() -> R,
        ) -> Result<R, SourceError> {
            self.0.set(Some(affinity));
            let result = work();
            self.0.set(None);
            Ok(result)
        }
    }

    struct FakeMsr {
        pinned: Rc<Cell<Option<ProcessorAffinity>>>,
        values: HashMap<(u16, usize, u64), u64>,
    }

    impl PawnIoTransport for FakeMsr {
        fn execute(
            &mut self,
            function: &str,
            input: &[u64],
            out_len: usize,
        ) -> Result<Vec<u64>, SourceError> {
            assert_eq!(function, "ioctl_read_msr");
            assert_eq!(out_len, 1);
            let pinned = self.pinned.get().expect("MSR read must be pinned");
            self.values
                .get(&(pinned.group, pinned.mask, input[0]))
                .map(|v| vec![*v])
                .ok_or_else(|| SourceError::Unavailable("STATUS_ACCESS_DENIED".into()))
        }
    }

    #[test]
    fn reads_each_core_and_package_pinned_with_cached_tjmax() {
        let pinned = Rc::new(Cell::new(None));
        let core0 = ProcessorAffinity {
            group: 0,
            mask: 0b01,
        };
        let core1 = ProcessorAffinity {
            group: 0,
            mask: 0b100,
        };
        let values = HashMap::from([
            ((0, 0b01, MSR_TEMPERATURE_TARGET), 0x0064_0000),
            ((0, 0b01, IA32_THERM_STATUS), 0x8826_0000),
            ((0, 0b01, IA32_PACKAGE_THERM_STATUS), 0x8820_0000),
            // Core 1: TjMax unreadable -> default 100; readout 0x30 (48).
            ((0, 0b100, IA32_THERM_STATUS), 0x8830_0000),
        ]);
        let mut reader = IntelMsrReader::new(
            FakeMsr {
                pinned: pinned.clone(),
                values,
            },
            FakePinner(pinned),
            vec![core0, core1],
            vec![core0],
        );
        let expected = vec![
            TemperatureReading {
                label: "cpu/Core 0".into(),
                celsius: 62.0,
            },
            TemperatureReading {
                label: "cpu/Core 1".into(),
                celsius: 52.0,
            },
            TemperatureReading {
                label: "cpu/Package 0".into(),
                celsius: 68.0,
            },
        ];
        assert_eq!(reader.sample(), expected);
        assert_eq!(reader.sample(), expected);
        assert_eq!(reader.tjmax.len(), 2);
    }

    #[test]
    fn skips_unreadable_cores() {
        let pinned = Rc::new(Cell::new(None));
        let mut reader = IntelMsrReader::new(
            FakeMsr {
                pinned: pinned.clone(),
                values: HashMap::new(),
            },
            FakePinner(pinned),
            vec![ProcessorAffinity { group: 0, mask: 1 }],
            Vec::new(),
        );
        assert!(reader.sample().is_empty());
    }
}
