//! Data run decoding, used only for `$MFT`'s own `$DATA` and `$BITMAP`.

#![forbid(unsafe_code)]

use super::error::RecordError;

/// More runs than this means a corrupt list.
pub const MAX_RUNS: usize = 65_536;

/// A contiguous piece of a stream. `lcn` is `None` for a sparse run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub lcn: Option<u64>,
    pub clusters: u64,
}

/// Decodes a run list. Each run is a header byte (low nibble: length
/// bytes, high nibble: offset bytes), an unsigned length and a signed LCN
/// delta; a zero header ends the list.
pub fn decode(bytes: &[u8], start_vcn: u64) -> Result<Vec<Run>, RecordError> {
    let mut runs = Vec::new();
    let mut at = 0usize;
    let mut vcn = start_vcn;
    let mut lcn: i64 = 0;
    loop {
        let header = *bytes.get(at).ok_or(RecordError::BadRunList)?;
        if header == 0 {
            return Ok(runs);
        }
        if runs.len() >= MAX_RUNS {
            return Err(RecordError::BadRunList);
        }
        let len_size = usize::from(header & 0x0F);
        let offset_size = usize::from(header >> 4);
        if len_size == 0 || len_size > 8 || offset_size > 8 {
            return Err(RecordError::BadRunList);
        }
        at += 1;
        let len_bytes = bytes
            .get(at..at + len_size)
            .ok_or(RecordError::BadRunList)?;
        let clusters = unsigned(len_bytes);
        if clusters == 0 {
            return Err(RecordError::BadRunList);
        }
        at += len_size;
        let run_lcn = if offset_size == 0 {
            None
        } else {
            let offset_bytes = bytes
                .get(at..at + offset_size)
                .ok_or(RecordError::BadRunList)?;
            at += offset_size;
            lcn = lcn
                .checked_add(signed(offset_bytes))
                .ok_or(RecordError::BadRunList)?;
            Some(u64::try_from(lcn).map_err(|_| RecordError::BadRunList)?)
        };
        runs.push(Run {
            vcn,
            lcn: run_lcn,
            clusters,
        });
        vcn = vcn.checked_add(clusters).ok_or(RecordError::BadRunList)?;
    }
}

fn unsigned(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0u64, |acc, &byte| (acc << 8) | u64::from(byte))
}

fn signed(bytes: &[u8]) -> i64 {
    let value = unsigned(bytes);
    let bits = bytes.len() * 8;
    if bits == 64 {
        return value as i64;
    }
    let sign = 1u64 << (bits - 1);
    if value & sign != 0 {
        (value | !((1u64 << bits) - 1)) as i64
    } else {
        value as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_decode_with_signed_deltas_and_sparse_gaps() {
        // 0x18 clusters at LCN 0x5634, 0x10 sparse, 0x20 at LCN 0x5634 - 0x10.
        let bytes = [
            0x21, 0x18, 0x34, 0x56, // run 1
            0x01, 0x10, // sparse run
            0x11, 0x20, 0xF0, // delta -16
            0x00,
        ];
        let runs = decode(&bytes, 0).unwrap();
        assert_eq!(
            runs,
            vec![
                Run {
                    vcn: 0,
                    lcn: Some(0x5634),
                    clusters: 0x18
                },
                Run {
                    vcn: 0x18,
                    lcn: None,
                    clusters: 0x10
                },
                Run {
                    vcn: 0x28,
                    lcn: Some(0x5624),
                    clusters: 0x20
                },
            ]
        );
    }

    #[test]
    fn malformed_lists_are_errors() {
        assert!(decode(&[], 0).is_err());
        assert!(decode(&[0x21, 0x18], 0).is_err());
        assert!(decode(&[0x90, 0x00], 0).is_err());
        assert!(
            decode(&[0x11, 0x05, 0x80, 0x00], 0).is_err(),
            "negative LCN"
        );
        assert!(decode(&[0x11, 0x00, 0x05, 0x00], 0).is_err(), "zero length");
    }
}
