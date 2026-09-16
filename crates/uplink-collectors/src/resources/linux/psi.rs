//! Parses Linux PSI (`/proc/pressure/{cpu,memory,io}`,
//! `<cgroup>/<unit>.service/{cpu,memory,io}.pressure`) pressure files. Same
//! `some avg10=.. avg60=.. avg300=.. total=..` / `full avg10=.. ...` format
//! at both paths, so [`parse_pressure_file`] is reused by [`super::cgroup`].

use std::path::Path;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PressureLine {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PressureFile {
    pub some: Option<PressureLine>,
    /// Absent for system-wide CPU pressure (the kernel only reports `some`
    /// there); present for memory/io and for all three inside cgroups.
    pub full: Option<PressureLine>,
}

/// Parses one `*.pressure` file's contents. Malformed/missing numeric
/// fields default to `0` rather than failing the whole line, so a kernel
/// adding new fields never breaks this parser.
pub fn parse_pressure_file(content: &str) -> PressureFile {
    let mut file = PressureFile::default();
    for line in content.lines() {
        let mut fields = line.split_whitespace();
        let Some(kind) = fields.next() else { continue };
        let mut values = PressureLine::default();
        for field in fields {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            match key {
                "avg10" => values.avg10 = value.parse().unwrap_or(0.0),
                "avg60" => values.avg60 = value.parse().unwrap_or(0.0),
                "avg300" => values.avg300 = value.parse().unwrap_or(0.0),
                "total" => values.total = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        match kind {
            "some" => file.some = Some(values),
            "full" => file.full = Some(values),
            _ => {}
        }
    }
    file
}

/// Reads and parses `path` (e.g. `/proc/pressure/cpu`); `None` when the
/// kernel/cgroup doesn't support PSI (older kernel, PSI disabled) - not an
/// error, since [`ResourceCapabilities::pressure_available`] carries that.
pub fn read_pressure_file(path: &Path) -> Option<PressureFile> {
    std::fs::read_to_string(path)
        .ok()
        .map(|c| parse_pressure_file(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cpu_pressure_with_only_some_line() {
        let fixture = include_str!("../../../tests/fixtures/resources/proc_pressure_cpu");
        let file = parse_pressure_file(fixture);
        assert_eq!(
            file.some,
            Some(PressureLine {
                avg10: 1.23,
                avg60: 0.98,
                avg300: 0.50,
                total: 123_456,
            })
        );
        assert_eq!(file.full, None);
    }

    #[test]
    fn parses_memory_pressure_with_some_and_full() {
        let fixture = include_str!("../../../tests/fixtures/resources/proc_pressure_memory");
        let file = parse_pressure_file(fixture);
        assert_eq!(
            file.some,
            Some(PressureLine {
                avg10: 2.5,
                avg60: 1.1,
                avg300: 0.75,
                total: 987_654,
            })
        );
        assert_eq!(
            file.full,
            Some(PressureLine {
                avg10: 0.10,
                avg60: 0.05,
                avg300: 0.01,
                total: 4_321,
            })
        );
    }

    #[test]
    fn tolerates_unknown_fields_and_blank_lines() {
        let file =
            parse_pressure_file("some avg10=1.00 avg60=1.00 avg300=1.00 total=1 extra=99\n\n");
        assert_eq!(file.some.unwrap().avg10, 1.0);
    }

    #[test]
    fn empty_content_yields_empty_file() {
        assert_eq!(parse_pressure_file(""), PressureFile::default());
    }
}
