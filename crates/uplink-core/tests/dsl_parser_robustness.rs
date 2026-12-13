//! Random token streams must produce a parse result, never a panic.

use uplink_core::checks::dsl::Condition;

const PIECES: &[&str] = &[
    "[STATUS]",
    "[BODY]",
    "[BODY].a",
    "[BODY].a[0]",
    "[BODY][",
    "[",
    "]",
    "[]",
    "[NOPE]",
    ".",
    "(",
    ")",
    ",",
    "len(",
    "has(",
    "pat(",
    "any(",
    "none(",
    "==",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "200",
    "-1",
    "1.5",
    "\"text\"",
    "\"",
    "'",
    "abc",
    "?",
    "&&",
    "||",
    "!",
    " ",
    "  ",
    "\t",
    "é",
];

/// Small deterministic generator so failures reproduce without a seed file.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize
    }
}

#[test]
fn random_token_streams_never_panic() {
    let mut rng = Lcg(0x5eed);
    for _ in 0..20_000 {
        let count = rng.next() % 9;
        let source: String = (0..count)
            .map(|_| PIECES[rng.next() % PIECES.len()])
            .collect::<Vec<_>>()
            .join(if rng.next().is_multiple_of(2) {
                " "
            } else {
                ""
            });
        let _ = Condition::parse(&source);
    }
}

#[test]
fn truncated_valid_conditions_never_panic() {
    let valid = "[BODY].items[0].name == pat(\"a*\") && len([BODY].items) >= 1";
    for end in 0..=valid.len() {
        if valid.is_char_boundary(end) {
            let _ = Condition::parse(&valid[..end]);
        }
    }
}
