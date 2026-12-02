//! Client-side CSV/JSON export table.
//!
//! The dialect matches `uplink_core::export::ExportTable`: CRLF rows with no trailing newline,
//! cells quoted only when needed, an empty CSV cell / JSON `null` for an unknown value and never
//! `0`. It differs in two ways: string cells that start with `=`, `+`, `-` or `@` get a leading
//! `'` in CSV so spreadsheets do not evaluate them (JSON is left untouched), and an empty table
//! renders as `[]`. Cells here are typed by the caller; the core table is built from agent rows.

use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub enum ExportCell {
    /// Unknown or absent: empty in CSV, `null` in JSON.
    Null,
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl From<&str> for ExportCell {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for ExportCell {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<i64> for ExportCell {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u64> for ExportCell {
    fn from(value: u64) -> Self {
        i64::try_from(value).map_or(Self::Float(value as f64), Self::Int)
    }
}

impl From<f64> for ExportCell {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<bool> for ExportCell {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl<T: Into<ExportCell>> From<Option<T>> for ExportCell {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

impl ExportCell {
    fn csv_text(&self) -> String {
        let text = match self {
            Self::Null => return String::new(),
            Self::Text(value) => guard_formula_injection(value),
            Self::Int(value) => value.to_string(),
            Self::Float(value) => value.to_string(),
            Self::Bool(value) => value.to_string(),
        };
        if text.contains(['"', '\r', '\n', ',']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text
        }
    }

    fn json_text(&self) -> String {
        match self {
            Self::Null => "null".into(),
            Self::Text(value) => json_string(value),
            Self::Int(value) => value.to_string(),
            Self::Float(value) if value.is_finite() => value.to_string(),
            Self::Float(_) => "null".into(),
            Self::Bool(value) => value.to_string(),
        }
    }
}

/// Only text is guarded: a negative number also starts with `-` and must stay a number.
fn guard_formula_injection(text: &str) -> String {
    if text.starts_with(['=', '+', '-', '@']) {
        format!("'{text}")
    } else {
        text.to_owned()
    }
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    pub const ALL: [Self; 2] = [Self::Csv, Self::Json];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
        }
    }

    pub fn file_name(self, base_name: &str) -> String {
        format!("{base_name}.{}", self.extension())
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExportTable {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<ExportCell>>,
}

impl ExportTable {
    pub fn new(columns: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            columns: columns.into_iter().map(Into::into).collect(),
            rows: Vec::new(),
        }
    }

    pub fn from_rows<T>(
        columns: impl IntoIterator<Item = impl Into<String>>,
        items: impl IntoIterator<Item = T>,
        to_row: impl Fn(T) -> Vec<ExportCell>,
    ) -> Self {
        let mut table = Self::new(columns);
        table.rows = items.into_iter().map(to_row).collect();
        table
    }

    pub fn push(&mut self, row: Vec<ExportCell>) {
        self.rows.push(row);
    }

    /// CRLF between rows, no trailing newline.
    pub fn to_csv(&self) -> String {
        let header = self
            .columns
            .iter()
            .map(|name| ExportCell::Text(name.clone()).csv_text())
            .collect::<Vec<_>>()
            .join(",");
        std::iter::once(header)
            .chain(self.rows.iter().map(|row| {
                row.iter()
                    .map(ExportCell::csv_text)
                    .collect::<Vec<_>>()
                    .join(",")
            }))
            .collect::<Vec<_>>()
            .join("\r\n")
    }

    /// One object per row, keys in column order, `null` for a missing cell. Values are not
    /// formula-guarded: JSON is not opened by spreadsheets and guarding would corrupt data.
    pub fn to_json(&self) -> String {
        if self.rows.is_empty() {
            return "[]".into();
        }
        let objects = self
            .rows
            .iter()
            .map(|row| {
                if self.columns.is_empty() {
                    return "  {}".to_owned();
                }
                let mut out = String::from("  {\n");
                for (index, column) in self.columns.iter().enumerate() {
                    let value = row.get(index).unwrap_or(&ExportCell::Null).json_text();
                    let separator = if index + 1 == self.columns.len() {
                        ""
                    } else {
                        ","
                    };
                    let _ = writeln!(out, "    {}: {value}{separator}", json_string(column));
                }
                out.push_str("  }");
                out
            })
            .collect::<Vec<_>>()
            .join(",\n");
        format!("[\n{objects}\n]")
    }

    pub fn render(&self, format: ExportFormat) -> Vec<u8> {
        match format {
            ExportFormat::Csv => self.to_csv(),
            ExportFormat::Json => self.to_json(),
        }
        .into_bytes()
    }

    /// Parses CSV produced by [`Self::to_csv`] back into rows of strings.
    pub fn parse_csv(csv: &str) -> Vec<Vec<String>> {
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut field = String::new();
        let mut in_quotes = false;
        let mut chars = csv.chars().peekable();
        while let Some(ch) = chars.next() {
            if in_quotes {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        field.push('"');
                        chars.next();
                    } else {
                        in_quotes = false;
                    }
                } else {
                    field.push(ch);
                }
                continue;
            }
            match ch {
                '"' => in_quotes = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                other => field.push(other),
            }
        }
        if !field.is_empty() || !row.is_empty() {
            row.push(field);
            rows.push(row);
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> ExportCell {
        ExportCell::from(s)
    }

    fn strings(rows: &[&[&str]]) -> Vec<Vec<String>> {
        rows.iter()
            .map(|r| r.iter().map(|s| (*s).to_owned()).collect())
            .collect()
    }

    mod csv_round_trip {
        use super::*;

        #[test]
        fn round_trips_plain_cells() {
            let mut table = ExportTable::new(["Name", "Count"]);
            table.push(vec![t("Alpha"), 1_i64.into()]);
            table.push(vec![t("Beta"), 2_i64.into()]);
            assert_eq!(
                ExportTable::parse_csv(&table.to_csv()),
                strings(&[&["Name", "Count"], &["Alpha", "1"], &["Beta", "2"]])
            );
        }

        #[test]
        fn quotes_and_round_trips_cells_containing_commas_quotes_and_newlines() {
            let mut table = ExportTable::new(["Name"]);
            table.push(vec![t("Comma, quote\", and\nnewline")]);
            assert_eq!(
                ExportTable::parse_csv(&table.to_csv()),
                strings(&[&["Name"], &["Comma, quote\", and\nnewline"]])
            );
        }

        #[test]
        fn round_trips_an_empty_row_set_headers_only() {
            let table = ExportTable::new(["A", "B"]);
            assert_eq!(
                ExportTable::parse_csv(&table.to_csv()),
                strings(&[&["A", "B"]])
            );
        }

        #[test]
        fn writes_crlf_rows_and_quotes_only_the_cells_that_need_it() {
            let mut table = ExportTable::new(["a", "b"]);
            table.push(vec![t("plain"), t("has \"quotes\", commas")]);
            assert_eq!(
                table.to_csv(),
                "a,b\r\nplain,\"has \"\"quotes\"\", commas\""
            );
        }

        #[test]
        fn produces_identical_bytes_for_identical_input() {
            let build = || {
                let mut table = ExportTable::new(["rtt_ms"]);
                table.push(vec![12.5.into()]);
                table.push(vec![ExportCell::Null]);
                table
            };
            assert_eq!(build().to_csv(), build().to_csv());
            assert_eq!(build().to_json(), build().to_json());
        }
    }

    mod unknown_values {
        use super::*;

        #[test]
        fn renders_a_null_cell_as_an_empty_csv_cell_never_zero_or_a_literal_string() {
            let mut table = ExportTable::new(["Value", "Other"]);
            table.push(vec![ExportCell::Null, t("present")]);
            assert_eq!(table.to_csv(), "Value,Other\r\n,present");
            assert_eq!(
                ExportTable::parse_csv(&table.to_csv()),
                strings(&[&["Value", "Other"], &["", "present"]])
            );
            assert!(!table.to_csv().contains('0'));
        }

        #[test]
        fn renders_a_null_cell_as_json_null_never_zero_or_an_empty_string() {
            let mut table = ExportTable::new(["rtt"]);
            table.push(vec![ExportCell::Null]);
            let parsed: serde_json::Value = serde_json::from_str(&table.to_json()).unwrap();
            assert_eq!(parsed, serde_json::json!([{ "rtt": null }]));
        }

        #[test]
        fn preserves_a_real_zero_or_empty_string_distinct_from_unknown() {
            let mut table = ExportTable::new(["count", "label"]);
            table.push(vec![0_i64.into(), t("")]);
            let parsed = ExportTable::parse_csv(&table.to_csv());
            assert_eq!(parsed[1], vec!["0".to_owned(), String::new()]);
            let json: serde_json::Value = serde_json::from_str(&table.to_json()).unwrap();
            assert_eq!(json, serde_json::json!([{ "count": 0, "label": "" }]));
        }

        #[test]
        fn renders_a_missing_trailing_cell_as_json_null_and_a_non_finite_float_as_null() {
            let mut table = ExportTable::new(["a", "b"]);
            table.push(vec![f64::NAN.into()]);
            let json: serde_json::Value = serde_json::from_str(&table.to_json()).unwrap();
            assert_eq!(json, serde_json::json!([{ "a": null, "b": null }]));
        }
    }

    mod formula_injection_guard {
        use super::*;

        #[test]
        fn guards_a_string_cell_with_a_leading_formula_character_in_csv() {
            for (raw, guarded) in [
                ("=cmd|' /c calc'!A0", "'=cmd|' /c calc'!A0"),
                ("+1+1", "'+1+1"),
                ("-2+3+cmd|' /c calc'!A0", "'-2+3+cmd|' /c calc'!A0"),
                (
                    "@SUM(1+1)*cmd|' /c calc'!A0",
                    "'@SUM(1+1)*cmd|' /c calc'!A0",
                ),
            ] {
                let mut table = ExportTable::new(["value"]);
                table.push(vec![t(raw)]);
                assert_eq!(ExportTable::parse_csv(&table.to_csv())[1][0], guarded);
            }
        }

        #[test]
        fn does_not_guard_a_value_with_no_leading_special_character() {
            let mut table = ExportTable::new(["value"]);
            table.push(vec![t("plain-ish text")]);
            assert_eq!(
                ExportTable::parse_csv(&table.to_csv())[1][0],
                "plain-ish text"
            );
        }

        #[test]
        fn does_not_guard_a_numeric_cell_even_when_its_string_form_starts_with_a_dash() {
            let mut table = ExportTable::new(["delta"]);
            table.push(vec![(-5_i64).into()]);
            assert_eq!(ExportTable::parse_csv(&table.to_csv())[1][0], "-5");
        }

        #[test]
        fn does_not_guard_json_output() {
            let mut table = ExportTable::new(["host"]);
            table.push(vec![t("-example.com")]);
            let json: serde_json::Value = serde_json::from_str(&table.to_json()).unwrap();
            assert_eq!(json, serde_json::json!([{ "host": "-example.com" }]));
        }

        #[test]
        fn guards_then_quotes_a_cell_that_needs_both() {
            let mut table = ExportTable::new(["value"]);
            table.push(vec![t("=1,2")]);
            let csv = table.to_csv();
            assert_eq!(csv, "value\r\n\"'=1,2\"");
            assert_eq!(ExportTable::parse_csv(&csv)[1][0], "'=1,2");
        }
    }

    mod format {
        use super::*;

        #[test]
        fn names_files_after_the_format() {
            assert_eq!(ExportFormat::Csv.file_name("report"), "report.csv");
            assert_eq!(ExportFormat::Json.file_name("report"), "report.json");
        }

        #[test]
        fn renders_json_with_two_space_indent_and_an_empty_array_for_no_rows() {
            let mut table = ExportTable::new(["a"]);
            assert_eq!(table.to_json(), "[]");
            table.push(vec![1_i64.into()]);
            assert_eq!(table.to_json(), "[\n  {\n    \"a\": 1\n  }\n]");
            assert_eq!(table.render(ExportFormat::Csv), b"a\r\n1".to_vec());
        }
    }
}
