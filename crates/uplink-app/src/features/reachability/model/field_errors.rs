//! Per-field validation messages, kept in the order they were raised.

/// One message per field; a later message for the same field replaces the earlier one in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldErrors<F> {
    entries: Vec<(F, String)>,
}

impl<F> Default for FieldErrors<F> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<F: Copy + Eq> FieldErrors<F> {
    pub fn set(&mut self, field: F, message: impl Into<String>) {
        let message = message.into();
        match self.entries.iter_mut().find(|(f, _)| *f == field) {
            Some(entry) => entry.1 = message,
            None => self.entries.push((field, message)),
        }
    }

    pub fn get(&self, field: F) -> Option<&str> {
        self.entries
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, m)| m.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The earliest raised message.
    pub fn first(&self) -> Option<&str> {
        self.entries.first().map(|(_, m)| m.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (F, &str)> {
        self.entries.iter().map(|(f, m)| (*f, m.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_raise_order_and_replaces_in_place() {
        let mut errors = FieldErrors::default();
        errors.set(2, "b");
        errors.set(1, "a");
        errors.set(2, "c");
        assert_eq!(errors.first(), Some("c"));
        assert_eq!(errors.get(1), Some("a"));
        assert_eq!(errors.len(), 2);
        assert!(errors.get(3).is_none());
    }
}
