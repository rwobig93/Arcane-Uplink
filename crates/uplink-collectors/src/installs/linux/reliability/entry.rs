//! One record of `journalctl -o json` output (one JSON object per line).

use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub struct JournalEntry {
    fields: Map<String, Value>,
}

impl JournalEntry {
    pub fn parse(line: &str) -> Option<Self> {
        match serde_json::from_str::<Value>(line.trim()).ok()? {
            Value::Object(fields) => Some(Self { fields }),
            _ => None,
        }
    }

    /// Every JSON object line in `text`; other lines (journalctl notices such
    /// as `-- No entries --`) are skipped.
    pub fn parse_all(text: &str) -> Vec<Self> {
        text.lines().filter_map(Self::parse).collect()
    }

    /// Field value as trimmed text, `None` when absent or empty.
    ///
    /// journalctl prints values that are not valid UTF-8 or contain control
    /// characters as arrays of bytes, repeated fields as arrays of values,
    /// and values over 4096 bytes as `null`.
    pub fn field(&self, name: &str) -> Option<String> {
        let text = match self.fields.get(name)? {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Array(items) if items.iter().all(Value::is_u64) => {
                let bytes: Vec<u8> = items
                    .iter()
                    .filter_map(|item| item.as_u64().and_then(|b| u8::try_from(b).ok()))
                    .collect();
                String::from_utf8_lossy(&bytes).into_owned()
            }
            Value::Array(items) => items.iter().find_map(Value::as_str)?.to_owned(),
            _ => return None,
        };
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub fn cursor(&self) -> Option<String> {
        self.field("__CURSOR")
    }

    pub fn boot_id(&self) -> Option<String> {
        self.field("_BOOT_ID")
    }

    /// Wall-clock time the entry was written, in Unix milliseconds.
    pub fn realtime_ms(&self) -> Option<i64> {
        self.usec_field_ms("__REALTIME_TIMESTAMP")
    }

    /// A microsecond timestamp field converted to Unix milliseconds.
    pub fn usec_field_ms(&self, name: &str) -> Option<i64> {
        self.field(name)?
            .parse::<i64>()
            .ok()
            .map(|usec| usec / 1000)
    }

    pub fn is_kernel(&self) -> bool {
        self.field("_TRANSPORT").as_deref() == Some("kernel")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_strings_numbers_byte_arrays_and_repeated_fields() {
        let entry = JournalEntry::parse(
            r#"{"A":" text\n","B":42,"C":[104,105],"D":["one","two"],"E":null,"F":""}"#,
        )
        .unwrap();
        assert_eq!(entry.field("A").as_deref(), Some("text"));
        assert_eq!(entry.field("B").as_deref(), Some("42"));
        assert_eq!(entry.field("C").as_deref(), Some("hi"));
        assert_eq!(entry.field("D").as_deref(), Some("one"));
        assert_eq!(entry.field("E"), None);
        assert_eq!(entry.field("F"), None);
        assert_eq!(entry.field("missing"), None);
    }

    #[test]
    fn skips_lines_that_are_not_json_objects() {
        let entries = JournalEntry::parse_all("-- No entries --\n[1]\n{\"__CURSOR\":\"c\"}\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].cursor().as_deref(), Some("c"));
    }

    #[test]
    fn converts_microsecond_timestamps_to_milliseconds() {
        let entry = JournalEntry::parse(r#"{"__REALTIME_TIMESTAMP":"1765000000123456"}"#).unwrap();
        assert_eq!(entry.realtime_ms(), Some(1_765_000_000_123));
    }
}
