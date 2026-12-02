//! Shared CSV/JSON export for any time-series or event table (item 5-2 step 9).
//!
//! One [`ExportTable`] carries headers plus typed [`Cell`]s and renders to
//! either format, so no feature reimplements serialisation. Output is
//! deterministic - the same table always produces the same bytes - which is
//! what the incident report's byte-stability rests on.
//!
//! The CSV dialect matches the desktop app's `crates/uplink-app/src/format/export.rs`
//! (CRLF rows, `"` doubling, quote only when needed) so a table exported by
//! the agent and the same table exported by the app agree.
//!
//! Round-tripping: JSON preserves types and distinguishes `null` from `""`;
//! CSV is untyped, so [`ExportTable::from_csv`] returns every cell as
//! [`Cell::Text`] and an empty field is indistinguishable from an empty
//! string. Compare with [`Cell::as_text`] when asserting a CSV round trip.

use std::fmt::Write as _;

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExportError {
    #[error("row {row} has {actual} cells but the table has {expected} headers")]
    Arity {
        row: usize,
        actual: usize,
        expected: usize,
    },
    #[error("export JSON must be an array of objects: {0}")]
    Json(String),
}

/// One exported value. [`Cell::Empty`] is unknown/absent data - never `0`.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Empty,
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl Cell {
    /// Rendering used by CSV and by round-trip comparisons.
    pub fn as_text(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Text(value) => value.clone(),
            Cell::Int(value) => value.to_string(),
            Cell::Float(value) => value.to_string(),
            Cell::Bool(value) => value.to_string(),
        }
    }

    /// CSV rendering: only text is guarded, since a negative number also starts with `-`.
    fn csv_text(&self) -> String {
        match self {
            Cell::Text(value) => guard_formula(value),
            other => other.as_text(),
        }
    }

    fn to_json(&self) -> String {
        match self {
            Cell::Empty => "null".to_string(),
            Cell::Text(value) => json_string(value),
            Cell::Int(value) => value.to_string(),
            Cell::Float(value) if value.is_finite() => value.to_string(),
            // JSON has no NaN/Infinity; absent beats a misleading number.
            Cell::Float(_) => "null".to_string(),
            Cell::Bool(value) => value.to_string(),
        }
    }
}

impl From<String> for Cell {
    fn from(value: String) -> Self {
        Cell::Text(value)
    }
}

impl From<&str> for Cell {
    fn from(value: &str) -> Self {
        Cell::Text(value.to_string())
    }
}

impl From<i64> for Cell {
    fn from(value: i64) -> Self {
        Cell::Int(value)
    }
}

impl From<u32> for Cell {
    fn from(value: u32) -> Self {
        Cell::Int(i64::from(value))
    }
}

impl From<u64> for Cell {
    fn from(value: u64) -> Self {
        i64::try_from(value).map_or(Cell::Text(value.to_string()), Cell::Int)
    }
}

impl From<f64> for Cell {
    fn from(value: f64) -> Self {
        Cell::Float(value)
    }
}

impl From<bool> for Cell {
    fn from(value: bool) -> Self {
        Cell::Bool(value)
    }
}

/// `None` is [`Cell::Empty`], keeping the None-not-0 rule end to end.
impl<T: Into<Cell>> From<Option<T>> for Cell {
    fn from(value: Option<T>) -> Self {
        value.map_or(Cell::Empty, Into::into)
    }
}

/// A row type that knows its own column layout.
pub trait ExportRow {
    fn headers() -> Vec<String>;
    fn cells(&self) -> Vec<Cell>;
}

/// Headers plus rows, renderable as CSV or JSON.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExportTable {
    headers: Vec<String>,
    rows: Vec<Vec<Cell>>,
}

impl ExportTable {
    pub fn new(headers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            headers: headers.into_iter().map(Into::into).collect(),
            rows: Vec::new(),
        }
    }

    /// Builds a table from typed rows.
    pub fn from_rows<R: ExportRow>(rows: impl IntoIterator<Item = R>) -> Result<Self, ExportError> {
        let mut table = Self::new(R::headers());
        for row in rows {
            table.push(row.cells())?;
        }
        Ok(table)
    }

    /// Appends a row, refusing one whose width does not match the headers.
    pub fn push(&mut self, cells: impl IntoIterator<Item = Cell>) -> Result<(), ExportError> {
        let cells: Vec<Cell> = cells.into_iter().collect();
        if cells.len() != self.headers.len() {
            return Err(ExportError::Arity {
                row: self.rows.len(),
                actual: cells.len(),
                expected: self.headers.len(),
            });
        }
        self.rows.push(cells);
        Ok(())
    }

    pub fn headers(&self) -> &[String] {
        &self.headers
    }

    pub fn rows(&self) -> &[Vec<Cell>] {
        &self.rows
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Looks a cell up by row index and header name.
    pub fn value(&self, row: usize, header: &str) -> Option<&Cell> {
        let column = self.headers.iter().position(|name| name == header)?;
        self.rows.get(row)?.get(column)
    }

    pub fn to_csv(&self) -> String {
        let mut lines = Vec::with_capacity(self.rows.len() + 1);
        lines.push(
            self.headers
                .iter()
                .map(|header| csv_escape(header))
                .collect::<Vec<_>>()
                .join(","),
        );
        for row in &self.rows {
            lines.push(
                row.iter()
                    .map(|cell| csv_escape(&cell.csv_text()))
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        lines.join("\r\n")
    }

    /// An array of objects, keys in header order (so the bytes are stable
    /// regardless of any map ordering).
    pub fn to_json(&self) -> String {
        let mut out = String::from("[\n");
        for (index, row) in self.rows.iter().enumerate() {
            out.push_str("  {\n");
            for (column, cell) in row.iter().enumerate() {
                let key = json_string(&self.headers[column]);
                let separator = if column + 1 == row.len() { "" } else { "," };
                let _ = writeln!(out, "    {key}: {}{separator}", cell.to_json());
            }
            out.push_str("  }");
            if index + 1 != self.rows.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push(']');
        out
    }

    /// Parses CSV produced by [`Self::to_csv`]. Every cell comes back as
    /// [`Cell::Text`] - CSV carries no types.
    pub fn from_csv(text: &str) -> Result<Self, ExportError> {
        let mut records = parse_csv(text).into_iter();
        let Some(headers) = records.next() else {
            return Ok(Self::default());
        };
        let mut table = Self::new(headers);
        for record in records {
            table.push(
                record
                    .into_iter()
                    .map(|field| Cell::Text(unguard_formula(field))),
            )?;
        }
        Ok(table)
    }

    /// Parses JSON produced by [`Self::to_json`]. Headers come from the first
    /// object, so their order is the JSON object's, not necessarily the
    /// original column order.
    pub fn from_json(text: &str) -> Result<Self, ExportError> {
        let parsed: serde_json::Value =
            serde_json::from_str(text).map_err(|err| ExportError::Json(err.to_string()))?;
        let serde_json::Value::Array(entries) = parsed else {
            return Err(ExportError::Json("expected an array".into()));
        };
        let mut table: Option<Self> = None;
        for entry in entries {
            let serde_json::Value::Object(fields) = entry else {
                return Err(ExportError::Json("expected an object per row".into()));
            };
            let table = table.get_or_insert_with(|| Self::new(fields.keys().cloned()));
            let cells = table
                .headers
                .iter()
                .map(|header| match fields.get(header) {
                    None | Some(serde_json::Value::Null) => Cell::Empty,
                    Some(serde_json::Value::Bool(value)) => Cell::Bool(*value),
                    Some(serde_json::Value::String(value)) => Cell::Text(value.clone()),
                    Some(serde_json::Value::Number(number)) => number
                        .as_i64()
                        .map(Cell::Int)
                        .or_else(|| number.as_f64().map(Cell::Float))
                        .unwrap_or(Cell::Empty),
                    Some(other) => Cell::Text(other.to_string()),
                })
                .collect::<Vec<_>>();
            table.push(cells)?;
        }
        Ok(table.unwrap_or_default())
    }
}

const FORMULA_TRIGGERS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];

/// Neutralises text a spreadsheet would evaluate as a formula by prefixing `'`.
fn guard_formula(text: &str) -> String {
    let unquoted = text.strip_prefix('\'').unwrap_or(text);
    if unquoted.starts_with(FORMULA_TRIGGERS) {
        format!("'{text}")
    } else {
        text.to_string()
    }
}

/// Inverse of [`guard_formula`].
fn unguard_formula(field: String) -> String {
    match field.strip_prefix('\'') {
        Some(rest)
            if rest
                .strip_prefix('\'')
                .unwrap_or(rest)
                .starts_with(FORMULA_TRIGGERS) =>
        {
            rest.to_string()
        }
        _ => field,
    }
}

fn csv_escape(text: &str) -> String {
    if text.contains(['"', ',', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn json_string(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}

fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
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
            ',' => record.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            other => field.push(other),
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time-series row, standing in for any chart export.
    struct SeriesRow {
        ts_unix_ms: i64,
        value: Option<f64>,
    }

    impl ExportRow for SeriesRow {
        fn headers() -> Vec<String> {
            vec!["Timestamp (unix ms)".into(), "Value".into()]
        }

        fn cells(&self) -> Vec<Cell> {
            vec![self.ts_unix_ms.into(), self.value.into()]
        }
    }

    /// An event row, standing in for any log/incident export.
    struct EventRow {
        kind: &'static str,
        summary: &'static str,
        acknowledged: bool,
    }

    impl ExportRow for EventRow {
        fn headers() -> Vec<String> {
            vec!["Kind".into(), "Summary".into(), "Acknowledged".into()]
        }

        fn cells(&self) -> Vec<Cell> {
            vec![
                self.kind.into(),
                self.summary.into(),
                self.acknowledged.into(),
            ]
        }
    }

    fn series_table() -> ExportTable {
        ExportTable::from_rows([
            SeriesRow {
                ts_unix_ms: 1_000,
                value: Some(12.5),
            },
            SeriesRow {
                ts_unix_ms: 2_000,
                value: None,
            },
            SeriesRow {
                ts_unix_ms: 3_000,
                value: Some(-0.25),
            },
        ])
        .expect("series table")
    }

    fn event_table() -> ExportTable {
        ExportTable::from_rows([
            EventRow {
                kind: "EndpointDown",
                summary: "t1 unreachable, loss begins at hop 5",
                acknowledged: false,
            },
            EventRow {
                kind: "PathChanged",
                // Commas, quotes and newlines all need CSV escaping.
                summary: "path changed (5 -> 6 hops), \"first\" at hop 2\nsecond line",
                acknowledged: true,
            },
        ])
        .expect("event table")
    }

    #[test]
    fn csv_round_trip_preserves_row_count_and_field_values() {
        for table in [series_table(), event_table()] {
            let parsed = ExportTable::from_csv(&table.to_csv()).expect("csv parses");
            assert_eq!(parsed.row_count(), table.row_count());
            assert_eq!(parsed.headers(), table.headers());
            for row in 0..table.row_count() {
                for header in table.headers() {
                    assert_eq!(
                        parsed.value(row, header).map(Cell::as_text),
                        table.value(row, header).map(Cell::as_text),
                        "row {row} column {header}"
                    );
                }
            }
        }
    }

    #[test]
    fn json_round_trip_preserves_types_and_distinguishes_null_from_empty_text() {
        for table in [series_table(), event_table()] {
            let parsed = ExportTable::from_json(&table.to_json()).expect("json parses");
            assert_eq!(parsed.row_count(), table.row_count());
            for row in 0..table.row_count() {
                for header in table.headers() {
                    assert_eq!(
                        parsed.value(row, header),
                        table.value(row, header),
                        "row {row} column {header}"
                    );
                }
            }
        }
        // An unknown number stays null, never 0.
        let json = series_table().to_json();
        assert!(json.contains("\"Value\": null"));
        assert!(!json.contains("\"Value\": 0"));
    }

    #[test]
    fn csv_guards_formula_text_and_round_trips() {
        let mut table = ExportTable::new(["Name", "Value"]);
        for text in [
            "=1+1", "+x", "-x", "@sum", "\tx", "\rx", "'=x", "''x", "plain", "it's",
        ] {
            table
                .push([Cell::Text(text.into()), Cell::Float(-0.25)])
                .unwrap();
        }
        let csv = table.to_csv();
        assert!(
            csv.contains("'=1+1,-0.25"),
            "text guarded, number untouched"
        );
        let parsed = ExportTable::from_csv(&csv).unwrap();
        for row in 0..table.row_count() {
            assert_eq!(
                parsed.value(row, "Name").map(Cell::as_text),
                table.value(row, "Name").map(Cell::as_text)
            );
        }
    }

    #[test]
    fn csv_quotes_only_the_fields_that_need_it() {
        let csv = event_table().to_csv();
        let lines: Vec<&str> = csv.split("\r\n").collect();
        assert_eq!(lines[0], "Kind,Summary,Acknowledged");
        assert!(lines[1].starts_with("EndpointDown,\"t1 unreachable, loss begins at hop 5\","));
        assert!(csv.contains("\"\"first\"\""), "quotes are doubled");
        assert_eq!(
            series_table().to_csv().split("\r\n").nth(2),
            Some("2000,"),
            "an unknown value is an empty field, not 0"
        );
    }

    #[test]
    fn rendering_is_byte_stable_across_calls() {
        let table = event_table();
        assert_eq!(table.to_csv(), table.to_csv());
        assert_eq!(table.to_json(), table.to_json());
        assert_eq!(event_table().to_json(), table.to_json());
    }

    #[test]
    fn a_row_of_the_wrong_width_is_refused() {
        let mut table = ExportTable::new(["A", "B"]);
        assert!(table.push([Cell::Int(1), Cell::Int(2)]).is_ok());
        let err = table.push([Cell::Int(1)]).unwrap_err();
        assert_eq!(
            err,
            ExportError::Arity {
                row: 1,
                actual: 1,
                expected: 2
            }
        );
        assert_eq!(table.row_count(), 1);
    }

    #[test]
    fn empty_tables_render_and_parse_without_rows() {
        let table = ExportTable::new(["A", "B"]);
        assert!(table.is_empty());
        assert_eq!(table.to_csv(), "A,B");
        assert_eq!(table.to_json(), "[\n]");
        assert_eq!(ExportTable::from_csv("").unwrap().row_count(), 0);
        assert_eq!(ExportTable::from_json("[]").unwrap().row_count(), 0);
        assert!(ExportTable::from_json("{}").is_err());
    }
}
