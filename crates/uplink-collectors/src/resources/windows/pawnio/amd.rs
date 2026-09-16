//! AMD path: Zen `Tctl` from SMN `THM_TCON_CUR_TMP` (0x59800) via the
//! upstream `AMDFamily17.bin` module's `ioctl_read_smn` (families
//! 0x17..=0x1A). Decoding and Tctl offsets follow Linux `k10temp`.

use std::ops::RangeInclusive;

use uplink_proto::resources::TemperatureReading;

use super::device::PawnIoTransport;
use crate::error::SourceError;

pub const AMD_FAMILY17_MODULE: &str = "AMDFamily17.bin";
pub const SUPPORTED_FAMILIES: RangeInclusive<u32> = 0x17..=0x1A;
pub const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;

const CUR_TEMP_SHIFT: u32 = 21;
const CUR_TEMP_RANGE_SEL: u32 = 1 << 19;
const CUR_TEMP_TJ_SEL_MASK: u32 = 0b11 << 16;

/// Tctl in degrees C: bits 31:21 in 0.125 C steps, minus 49 C when the
/// range-select bit is set or TJ-select bits 17:16 are both set.
pub fn decode_tctl(raw: u32) -> f64 {
    let mut millis = i64::from(raw >> CUR_TEMP_SHIFT) * 125;
    if raw & CUR_TEMP_RANGE_SEL != 0 || raw & CUR_TEMP_TJ_SEL_MASK == CUR_TEMP_TJ_SEL_MASK {
        millis -= 49_000;
    }
    millis as f64 / 1000.0
}

/// Known Tctl-to-Tdie offsets (`k10temp` `tctl_offset_table`); `None` means
/// Tctl already equals Tdie.
pub fn tctl_offset(family: u32, brand: &str) -> Option<f64> {
    const TABLE: &[(u32, &str, f64)] = &[
        (0x17, "AMD Ryzen 5 1600X", 20.0),
        (0x17, "AMD Ryzen 7 1700X", 20.0),
        (0x17, "AMD Ryzen 7 1800X", 20.0),
        (0x17, "AMD Ryzen 7 2700X", 10.0),
        (0x17, "AMD Ryzen Threadripper 19", 27.0),
        (0x17, "AMD Ryzen Threadripper 29", 27.0),
    ];
    TABLE
        .iter()
        .find(|(f, prefix, _)| *f == family && brand.contains(prefix))
        .map(|(_, _, offset)| *offset)
}

pub struct AmdSmnReader<T> {
    transport: T,
    tdie_offset: Option<f64>,
}

impl<T: PawnIoTransport> AmdSmnReader<T> {
    pub fn new(transport: T, family: u32, brand: &str) -> Self {
        Self {
            transport,
            tdie_offset: tctl_offset(family, brand),
        }
    }

    /// `cpu/Tctl`, plus `cpu/Tdie` when a known offset applies.
    pub fn sample(&mut self) -> Vec<TemperatureReading> {
        match self.read_tctl() {
            Ok(tctl) => {
                let mut readings = vec![TemperatureReading {
                    label: "cpu/Tctl".into(),
                    celsius: tctl,
                }];
                if let Some(offset) = self.tdie_offset {
                    readings.push(TemperatureReading {
                        label: "cpu/Tdie".into(),
                        celsius: tctl - offset,
                    });
                }
                readings
            }
            Err(err) => {
                tracing::debug!(%err, "PawnIO AMD SMN read failed");
                Vec::new()
            }
        }
    }

    fn read_tctl(&mut self) -> Result<f64, SourceError> {
        let raw = self
            .transport
            .execute("ioctl_read_smn", &[SMN_THM_TCON_CUR_TMP], 1)?
            .first()
            .copied()
            .ok_or_else(|| SourceError::Parse("empty ioctl_read_smn response".into()))?;
        Ok(decode_tctl(raw as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_tctl_register() {
        // 45 C = 360 steps of 0.125.
        assert_eq!(decode_tctl(360 << 21), 45.0);
        // Range-select set: (45 + 49) C encoded, 49 subtracted.
        assert_eq!(decode_tctl((752 << 21) | (1 << 19)), 45.0);
        // TJ-select both bits set also subtracts 49.
        assert_eq!(decode_tctl((752 << 21) | (0b11 << 16)), 45.0);
        // Only one TJ-select bit set does not.
        assert_eq!(decode_tctl((360 << 21) | (0b01 << 16)), 45.0);
        // Fractional steps and ignored low bits.
        assert_eq!(decode_tctl((419 << 21) | 0xFFF), 52.375);
    }

    #[test]
    fn tctl_offsets_match_k10temp_table() {
        assert_eq!(
            tctl_offset(0x17, "AMD Ryzen 7 1700X Eight-Core Processor"),
            Some(20.0)
        );
        assert_eq!(
            tctl_offset(0x17, "AMD Ryzen Threadripper 2990WX 32-Core Processor"),
            Some(27.0)
        );
        assert_eq!(
            tctl_offset(0x19, "AMD Ryzen 7 5800X 8-Core Processor"),
            None
        );
        assert_eq!(
            tctl_offset(0x17, "AMD Ryzen 7 1700 Eight-Core Processor"),
            None
        );
    }

    struct FakeSmn(Option<u64>);

    impl PawnIoTransport for FakeSmn {
        fn execute(
            &mut self,
            function: &str,
            input: &[u64],
            out_len: usize,
        ) -> Result<Vec<u64>, SourceError> {
            assert_eq!(
                (function, input, out_len),
                ("ioctl_read_smn", &[0x59800u64][..], 1)
            );
            self.0
                .map(|v| vec![v])
                .ok_or_else(|| SourceError::Unavailable("STATUS_NOT_SUPPORTED".into()))
        }
    }

    #[test]
    fn reports_tctl_and_tdie_with_offset() {
        let mut reader = AmdSmnReader::new(FakeSmn(Some(560 << 21)), 0x17, "AMD Ryzen 7 1800X");
        assert_eq!(
            reader.sample(),
            vec![
                TemperatureReading {
                    label: "cpu/Tctl".into(),
                    celsius: 70.0
                },
                TemperatureReading {
                    label: "cpu/Tdie".into(),
                    celsius: 50.0
                },
            ]
        );
        let mut zen3 = AmdSmnReader::new(FakeSmn(Some(360 << 21)), 0x19, "AMD Ryzen 9 5950X");
        assert_eq!(zen3.sample().len(), 1);
    }

    #[test]
    fn read_failure_yields_no_readings() {
        let mut reader = AmdSmnReader::new(FakeSmn(None), 0x19, "");
        assert!(reader.sample().is_empty());
    }
}
