//! Validation for the "Auto Update Allowed Hours" editor. A text field can carry anything, so the
//! `HH:MM` shape is checked before a save is allowed.

pub const INVALID_TIME: &str = "Enter a valid time (HH:MM).";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationResult {
    pub valid: bool,
    pub error: Option<&'static str>,
}

impl ValidationResult {
    fn ok() -> Self {
        Self {
            valid: true,
            error: None,
        }
    }

    fn invalid(error: &'static str) -> Self {
        Self {
            valid: false,
            error: Some(error),
        }
    }
}

/// Accepts exactly `HH:MM` with hours 00-23 and minutes 00-59.
pub fn validate_time_input(value: &str) -> ValidationResult {
    let bytes = value.as_bytes();
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let shaped =
        bytes.len() == 5 && digit(0) && digit(1) && bytes[2] == b':' && digit(3) && digit(4);
    if shaped {
        let hours = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
        let minutes = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
        if hours <= 23 && minutes <= 59 {
            return ValidationResult::ok();
        }
    }
    ValidationResult::invalid(INVALID_TIME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_full_day_range() {
        for value in ["00:00", "03:00", "09:59", "19:30", "23:59"] {
            assert!(validate_time_input(value).valid, "{value}");
        }
    }

    #[test]
    fn rejects_out_of_range_values() {
        for value in ["24:00", "12:60", "99:99", "30:00"] {
            assert!(!validate_time_input(value).valid, "{value}");
        }
    }

    #[test]
    fn rejects_malformed_values() {
        for value in [
            "", "3:00", "03:0", "0300", "03-00", "03:00 ", " 03:00", "ab:cd", "+3:00",
        ] {
            let result = validate_time_input(value);
            assert!(!result.valid, "{value:?}");
            assert_eq!(result.error, Some(INVALID_TIME));
        }
    }

    #[test]
    fn valid_values_carry_no_error() {
        assert_eq!(validate_time_input("04:15").error, None);
    }
}
