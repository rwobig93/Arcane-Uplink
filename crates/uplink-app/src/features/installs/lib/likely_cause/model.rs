//! Result types of the likely-cause engine.

/// How sure the engine is. The UI shows it as a badge so a guess never reads as certain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low confidence",
            Self::Medium => "Medium confidence",
            Self::High => "High confidence",
        }
    }
}

/// One word or phrase of a web search. Quoted terms must match exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTerm {
    pub text: String,
    pub quoted: bool,
}

impl SearchTerm {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            quoted: false,
        }
    }

    pub fn quoted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            quoted: true,
        }
    }

    /// The term as it appears in a query string.
    pub fn render(&self) -> String {
        if self.quoted {
            format!("\"{}\"", self.text)
        } else {
            self.text.clone()
        }
    }
}

/// Search terms in priority order. The URL is built elsewhere.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchPlan {
    pub terms: Vec<SearchTerm>,
}

impl SearchPlan {
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// The terms joined into one query string.
    pub fn query(&self) -> String {
        self.terms
            .iter()
            .map(SearchTerm::render)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A probable explanation of a reliability record with what to try next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LikelyCause {
    pub id: &'static str,
    pub headline: String,
    pub explanation: String,
    pub steps: Vec<String>,
    pub confidence: Confidence,
    pub search: SearchPlan,
}
