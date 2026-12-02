//! Strict `HH:MM` wall-clock time shared by every time-of-day text field.

/// A time of day with minute precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeOfDay {
    minute_of_day: u16,
}

impl TimeOfDay {
    /// Accepts exactly two digits, a colon and two digits, with hours 00-23 and minutes 00-59.
    /// No sign, whitespace or short forms.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let digit = |i: usize| bytes[i].is_ascii_digit();
        if bytes.len() != 5 || !digit(0) || !digit(1) || bytes[2] != b':' || !digit(3) || !digit(4)
        {
            return None;
        }
        let hours = u16::from(bytes[0] - b'0') * 10 + u16::from(bytes[1] - b'0');
        let minutes = u16::from(bytes[3] - b'0') * 10 + u16::from(bytes[4] - b'0');
        (hours < 24 && minutes < 60).then_some(Self {
            minute_of_day: hours * 60 + minutes,
        })
    }

    pub fn minute_of_day(self) -> u16 {
        self.minute_of_day
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_full_day_range() {
        for (text, minutes) in [
            ("00:00", 0),
            ("07:05", 425),
            ("22:00", 1320),
            ("23:59", 1439),
        ] {
            assert_eq!(
                TimeOfDay::parse(text).unwrap().minute_of_day(),
                minutes,
                "{text}"
            );
        }
    }

    #[test]
    fn refuses_everything_else() {
        for bad in [
            "",
            "24:00",
            "12:60",
            "99:99",
            "7:05",
            "03:0",
            "0300",
            "03-00",
            "03:00 ",
            " 03:00",
            "ab:cd",
            "+3:00",
            "-1:00",
            "123:00",
            "03:000",
            "０３:００",
        ] {
            assert_eq!(TimeOfDay::parse(bad), None, "{bad:?}");
        }
    }
}
