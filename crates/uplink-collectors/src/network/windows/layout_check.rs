//! Decides per Kernel-Network event id whether the fixed-offset decoder may
//! replace the schema parser. The offsets come from one Windows build's
//! manifest, so each session confirms them against the parser first.
//!
//! An id is confirmed once [`LayoutChecks::REQUIRED_AGREEMENTS`] events decoded
//! the same both ways and every field the collector uses has been pinned. A
//! field is pinned by an event whose value for it occurs at one place only in
//! the payload: the parser returned that value, so it must have read the same
//! place. Equal results alone would prove little, for example when all fields
//! are zero or when both addresses of a loopback flow are the same.

use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

use super::events::{
    decode_kernel_network_fixed, kernel_network_slot, DecodeError, KernelNetEvent, NetOp,
    PayloadLayout, KERNEL_NETWORK_EVENTS,
};

const PINNED_PID: u32 = 1 << 8;
const PINNED_SIZE: u32 = 1 << 9;
const PINNED_DADDR: u32 = 1 << 10;
const PINNED_SADDR: u32 = 1 << 11;
const PINNED_DPORT: u32 = 1 << 12;
const PINNED_SPORT: u32 = 1 << 13;
const REJECTED: u32 = 1 << 14;
/// Low bits: agreements, saturating at the required number.
const AGREEMENTS: u32 = 0xff;

const CONFIRMED: u32 = LayoutChecks::REQUIRED_AGREEMENTS
    | PINNED_PID
    | PINNED_SIZE
    | PINNED_DADDR
    | PINNED_SADDR
    | PINNED_DPORT
    | PINNED_SPORT;

/// What one comparison changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckOutcome {
    Unchanged,
    /// The first difference for this id, reported once.
    Rejected,
}

/// Check state for every event id of one trace session.
///
/// ETW normally delivers from a single thread, but each id is one
/// self-contained atomic word, so concurrent callbacks are safe too: a
/// rejection is never lost and always outranks agreements. Nothing else is
/// published through the word, so relaxed ordering is enough.
#[derive(Debug)]
pub(super) struct LayoutChecks {
    states: [AtomicU32; KERNEL_NETWORK_EVENTS.len()],
}

impl LayoutChecks {
    /// Equal events needed per id before the fixed decoder takes over.
    pub(super) const REQUIRED_AGREEMENTS: u32 = 16;

    /// Real payloads are below 100 bytes; longer ones are not searched.
    const MAX_SEARCHED_PAYLOAD: usize = 256;

    pub(super) fn new() -> Self {
        Self {
            states: std::array::from_fn(|slot| {
                // Connection events report no bytes and their size is never
                // used, so it must not hold up confirmation.
                AtomicU32::new(match KERNEL_NETWORK_EVENTS[slot].2 {
                    NetOp::Send | NetOp::Recv => 0,
                    NetOp::Connect | NetOp::Accept | NetOp::Disconnect => PINNED_SIZE,
                })
            }),
        }
    }

    /// Whether the fixed decoder may be used for `event_id`.
    pub(super) fn is_confirmed(&self, event_id: u16) -> bool {
        kernel_network_slot(event_id)
            .is_some_and(|slot| self.states[slot].load(Ordering::Relaxed) == CONFIRMED)
    }

    /// Compares one event's `parsed` result with the fixed decoder.
    /// `parse_without_header` is the parser's result for header PID 0: with the
    /// real header PID, a wrong `PID` offset could hide behind the fallback.
    /// Events the fixed decoder does not cover (other version, short payload)
    /// leave the state as it is.
    pub(super) fn check(
        &self,
        event_id: u16,
        version: u8,
        header_pid: u32,
        payload: &[u8],
        parsed: &Result<Option<KernelNetEvent>, DecodeError>,
        parse_without_header: impl FnOnce() -> Result<Option<KernelNetEvent>, DecodeError>,
    ) -> CheckOutcome {
        let Some(slot) = kernel_network_slot(event_id) else {
            return CheckOutcome::Unchanged;
        };
        let state = &self.states[slot];
        let current = state.load(Ordering::Relaxed);
        if current & REJECTED != 0 {
            return CheckOutcome::Unchanged;
        }
        let fixed = |pid| decode_kernel_network_fixed(event_id, version, pid, payload);
        let (Ok(with_header), Ok(without_header)) = (fixed(header_pid), fixed(0)) else {
            return CheckOutcome::Unchanged;
        };
        if parsed.as_ref() != Ok(&with_header) {
            return Self::reject(state);
        }
        // An id can wait long for its last field, for example while it only
        // sees loopback traffic. Events that add nothing must stay cheap then.
        let pinned = Self::pinned_fields(&KERNEL_NETWORK_EVENTS[slot].3, payload, !current);
        if pinned == 0 && current & AGREEMENTS == Self::REQUIRED_AGREEMENTS {
            return CheckOutcome::Unchanged;
        }
        if parse_without_header() != Ok(without_header) {
            return Self::reject(state);
        }
        // Without a payload PID both sides gave "ignored" or used the header:
        // equal, but no evidence.
        if without_header.is_some() {
            let add = |state: u32| {
                let agreements = (state & AGREEMENTS) + 1;
                (state & !AGREEMENTS) | pinned | agreements.min(Self::REQUIRED_AGREEMENTS)
            };
            let _ = state.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |s| Some(add(s)));
        }
        CheckOutcome::Unchanged
    }

    fn reject(state: &AtomicU32) -> CheckOutcome {
        match state.fetch_or(REJECTED, Ordering::Relaxed) & REJECTED {
            0 => CheckOutcome::Rejected,
            _ => CheckOutcome::Unchanged,
        }
    }

    /// The fields among `wanted` whose position this payload pins.
    fn pinned_fields(layout: &PayloadLayout, payload: &[u8], wanted: u32) -> u32 {
        if payload.len() > Self::MAX_SEARCHED_PAYLOAD {
            return 0;
        }
        [
            (&layout.pid, PINNED_PID),
            (&layout.size, PINNED_SIZE),
            (&layout.daddr, PINNED_DADDR),
            (&layout.saddr, PINNED_SADDR),
            (&layout.dport, PINNED_DPORT),
            (&layout.sport, PINNED_SPORT),
        ]
        .into_iter()
        .filter(|(field, bit)| wanted & bit != 0 && Self::occurs_once(payload, field))
        .fold(0, |pinned, (_, bit)| pinned | bit)
    }

    fn occurs_once(payload: &[u8], field: &Range<usize>) -> bool {
        payload.get(field.clone()).is_some_and(|value| {
            !payload
                .windows(value.len())
                .enumerate()
                .any(|(at, window)| at != field.start && window == value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER_PID: u32 = 77;
    const REQUIRED: u32 = LayoutChecks::REQUIRED_AGREEMENTS;

    /// IPv4 payload; every argument is the field as laid out in memory.
    fn ipv4(pid: u32, size: u32, daddr: [u8; 4], saddr: [u8; 4], ports: [u8; 4]) -> Vec<u8> {
        let mut payload = pid.to_le_bytes().to_vec();
        payload.extend(size.to_le_bytes());
        payload.extend(daddr);
        payload.extend(saddr);
        payload.extend(ports);
        payload.extend([0; 8]);
        payload
    }

    fn telling() -> Vec<u8> {
        ipv4(
            4_812,
            1_460,
            [93, 184, 216, 34],
            [10, 1, 2, 5],
            [1, 187, 200, 9],
        )
    }

    /// Feeds `payload` with a parser that agrees with the fixed decoder.
    fn agree(checks: &LayoutChecks, event_id: u16, version: u8, payload: &[u8]) -> CheckOutcome {
        let parser = |pid| {
            decode_kernel_network_fixed(event_id, 0, pid, payload)
                .map_err(|_| DecodeError::MissingProperty("PID"))
        };
        checks.check(
            event_id,
            version,
            HEADER_PID,
            payload,
            &parser(HEADER_PID),
            || parser(0),
        )
    }

    /// Feeds `payload` with a parser that reads `read_by_parser` instead.
    fn differ(
        checks: &LayoutChecks,
        event_id: u16,
        payload: &[u8],
        read_by_parser: &[u8],
    ) -> CheckOutcome {
        let parser = |pid| {
            decode_kernel_network_fixed(event_id, 0, pid, read_by_parser)
                .map_err(|_| DecodeError::MissingProperty("PID"))
        };
        checks.check(
            event_id,
            0,
            HEADER_PID,
            payload,
            &parser(HEADER_PID),
            || parser(0),
        )
    }

    #[test]
    fn enough_telling_agreements_confirm_only_that_id() {
        let checks = LayoutChecks::new();
        for _ in 1..REQUIRED {
            agree(&checks, 10, 0, &telling());
            assert!(!checks.is_confirmed(10));
        }
        agree(&checks, 10, 0, &telling());
        assert!(checks.is_confirmed(10));
        assert!(!checks.is_confirmed(11));
        assert!(!checks.is_confirmed(14));
    }

    #[test]
    fn one_difference_keeps_the_parser_for_that_id_and_is_reported_once() {
        let checks = LayoutChecks::new();
        let mut swapped = telling();
        swapped[8..16].rotate_left(4);
        agree(&checks, 10, 0, &telling());
        assert_eq!(
            differ(&checks, 10, &telling(), &swapped),
            CheckOutcome::Rejected
        );
        assert_eq!(
            differ(&checks, 10, &telling(), &swapped),
            CheckOutcome::Unchanged
        );
        for _ in 0..REQUIRED * 2 {
            agree(&checks, 10, 0, &telling());
            agree(&checks, 11, 0, &telling());
        }
        assert!(!checks.is_confirmed(10));
        assert!(checks.is_confirmed(11));
    }

    #[test]
    fn a_parser_error_on_a_covered_payload_is_a_difference() {
        let checks = LayoutChecks::new();
        assert_eq!(differ(&checks, 10, &telling(), &[]), CheckOutcome::Rejected);
    }

    #[test]
    fn a_wrong_pid_offset_cannot_hide_behind_the_header_pid() {
        let checks = LayoutChecks::new();
        let payload = ipv4(HEADER_PID, 1, [1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]);
        let mut without_pid = payload.clone();
        without_pid[..4].fill(0);
        assert_eq!(
            differ(&checks, 10, &payload, &without_pid),
            CheckOutcome::Rejected
        );
    }

    #[test]
    fn short_payloads_and_other_versions_are_not_evidence() {
        let checks = LayoutChecks::new();
        for _ in 0..REQUIRED * 2 {
            agree(&checks, 10, 1, &telling());
            agree(&checks, 10, 0, &telling()[..19]);
        }
        assert!(!checks.is_confirmed(10));
        for _ in 1..REQUIRED {
            agree(&checks, 10, 0, &telling());
        }
        assert!(!checks.is_confirmed(10));
        agree(&checks, 10, 0, &telling());
        assert!(checks.is_confirmed(10));
    }

    #[test]
    fn ambiguous_events_wait_for_events_that_pin_the_missing_fields() {
        let loopback = ipv4(
            4_812,
            1_460,
            [127, 0, 0, 1],
            [127, 0, 0, 1],
            [1, 187, 200, 9],
        );
        let same_ports = ipv4(
            4_812,
            1_460,
            [93, 184, 216, 34],
            [10, 1, 2, 5],
            [20, 233, 20, 233],
        );
        let no_bytes = ipv4(
            4_812,
            0,
            [93, 184, 216, 34],
            [10, 1, 2, 5],
            [1, 187, 200, 9],
        );
        let no_pid = ipv4(
            0,
            1_460,
            [93, 184, 216, 34],
            [10, 1, 2, 5],
            [1, 187, 200, 9],
        );
        for weak in [vec![0; 28], loopback, same_ports, no_bytes, no_pid] {
            let checks = LayoutChecks::new();
            for _ in 0..REQUIRED * 2 {
                agree(&checks, 10, 0, &weak);
            }
            assert!(!checks.is_confirmed(10), "{weak:?}");
            for _ in 0..REQUIRED {
                agree(&checks, 10, 0, &telling());
            }
            assert!(checks.is_confirmed(10), "{weak:?}");
        }
    }

    #[test]
    fn fields_can_be_pinned_by_different_events() {
        let checks = LayoutChecks::new();
        let addresses = ipv4(4_812, 9, [1, 2, 3, 4], [5, 6, 7, 8], [20, 233, 20, 233]);
        let ports = ipv4(4_812, 9, [127, 0, 0, 1], [127, 0, 0, 1], [1, 187, 200, 9]);
        for _ in 0..REQUIRED {
            agree(&checks, 10, 0, &addresses);
        }
        assert!(!checks.is_confirmed(10));
        agree(&checks, 10, 0, &ports);
        assert!(checks.is_confirmed(10));
    }

    #[test]
    fn waiting_for_one_field_does_not_parse_every_event_twice() {
        let checks = LayoutChecks::new();
        let loopback = ipv4(4_812, 9, [127, 0, 0, 1], [127, 0, 0, 1], [1, 187, 200, 9]);
        for _ in 0..REQUIRED {
            agree(&checks, 10, 0, &loopback);
        }
        let parsed = Ok(decode_kernel_network_fixed(10, 0, HEADER_PID, &loopback).unwrap());
        let outcome = checks.check(10, 0, HEADER_PID, &loopback, &parsed, || {
            panic!("second parse of an event that adds nothing")
        });
        assert_eq!(outcome, CheckOutcome::Unchanged);
        assert!(!checks.is_confirmed(10));

        let mut swapped = loopback.clone();
        swapped[16..20].rotate_left(2);
        assert_eq!(
            differ(&checks, 10, &loopback, &swapped),
            CheckOutcome::Rejected
        );
    }

    #[test]
    fn connection_events_do_not_need_a_size() {
        let no_bytes = ipv4(
            4_812,
            0,
            [93, 184, 216, 34],
            [10, 1, 2, 5],
            [1, 187, 200, 9],
        );
        let checks = LayoutChecks::new();
        for id in [10, 12, 13, 15] {
            for _ in 0..REQUIRED {
                agree(&checks, id, 0, &no_bytes);
            }
        }
        assert!(!checks.is_confirmed(10));
        for id in [12, 13, 15] {
            assert!(checks.is_confirmed(id));
        }
    }

    #[test]
    fn a_rejection_survives_concurrent_agreements() {
        let checks = LayoutChecks::new();
        let mut swapped = telling();
        swapped[16..20].rotate_left(2);
        let rejections: usize = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        let mut rejections = 0;
                        for round in 0..2_000 {
                            agree(&checks, 10, 0, &telling());
                            if round % 100 == 5
                                && differ(&checks, 10, &telling(), &swapped)
                                    == CheckOutcome::Rejected
                            {
                                rejections += 1;
                            }
                        }
                        rejections
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(rejections, 1);
        assert!(!checks.is_confirmed(10));
    }
}
