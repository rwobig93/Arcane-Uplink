//! Gatus-style condition DSL for service checks: lexer, typed AST,
//! recursive-descent parser and evaluator.
//!
//! Grammar - exactly one comparison per condition, matching Gatus:
//!
//! ```text
//! condition   := operand comparator operand
//! operand     := placeholder | function | literal
//! placeholder := '[' NAME ']' selector*
//! selector    := '.' WORD | '[' INT ']'              // [BODY] only
//! function    := 'len' '(' operand ')'
//!              | 'has' '(' operand ')'
//!              | 'pat' '(' PATTERN ')'
//!              | 'any' '(' literal { ',' literal } ')'
//! comparator  := '==' | '!=' | '<' | '<=' | '>' | '>='
//! literal     := INT | FLOAT | DURATION | BOOL | WORD | '"' TEXT '"'
//! ```
//!
//! There is no `eval` and no regex engine: `pat(...)` is a `*` glob matched by
//! a linear two-pointer walk. Every [`ParseError`] names the offending token
//! and its offset, so the UI can point at it. Conditions are limited to
//! [`MAX_CONDITION_BYTES`] and [`MAX_CONDITION_DEPTH`].

use std::fmt;
use std::time::Duration;

use thiserror::Error;

use super::context::{CheckContext, Value};

/// Longest condition source in bytes.
pub const MAX_CONDITION_BYTES: usize = 1024;

/// Most function calls nested in one operand. The parser and the evaluator
/// recurse once per level, so this bounds their stack use.
pub const MAX_CONDITION_DEPTH: usize = 8;

/// A condition that failed to parse, naming the token responsible.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message} (offset {offset}, token '{token}')")]
pub struct ParseError {
    pub message: String,
    /// The offending token's text, or `""` at end of input.
    pub token: String,
    /// Character offset of the offending token in the source condition.
    pub offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Comparator {
    fn as_str(self) -> &'static str {
        match self {
            Comparator::Eq => "==",
            Comparator::Ne => "!=",
            Comparator::Lt => "<",
            Comparator::Le => "<=",
            Comparator::Gt => ">",
            Comparator::Ge => ">=",
        }
    }

    /// `==` and `!=` are the only comparators `pat(...)`/`any(...)` accept.
    fn is_equality(self) -> bool {
        matches!(self, Comparator::Eq | Comparator::Ne)
    }
}

impl fmt::Display for Comparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The bracketed tokens a condition can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaceholderKind {
    Status,
    ResponseTime,
    Body,
    Ip,
    Connected,
    CertificateExpiration,
    DnsRcode,
}

impl PlaceholderKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "STATUS" => Some(PlaceholderKind::Status),
            "RESPONSE_TIME" => Some(PlaceholderKind::ResponseTime),
            "BODY" => Some(PlaceholderKind::Body),
            "IP" => Some(PlaceholderKind::Ip),
            "CONNECTED" => Some(PlaceholderKind::Connected),
            "CERTIFICATE_EXPIRATION" => Some(PlaceholderKind::CertificateExpiration),
            "DNS_RCODE" => Some(PlaceholderKind::DnsRcode),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PlaceholderKind::Status => "STATUS",
            PlaceholderKind::ResponseTime => "RESPONSE_TIME",
            PlaceholderKind::Body => "BODY",
            PlaceholderKind::Ip => "IP",
            PlaceholderKind::Connected => "CONNECTED",
            PlaceholderKind::CertificateExpiration => "CERTIFICATE_EXPIRATION",
            PlaceholderKind::DnsRcode => "DNS_RCODE",
        }
    }
}

/// One step of a `[BODY]` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Field(String),
    Index(usize),
}

impl fmt::Display for PathSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathSegment::Field(name) => write!(f, ".{name}"),
            PathSegment::Index(index) => write!(f, "[{index}]"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub kind: PlaceholderKind,
    /// Always empty except for `[BODY]`.
    pub path: Vec<PathSegment>,
}

impl fmt::Display for Placeholder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}]", self.kind.as_str())?;
        for segment in &self.path {
            write!(f, "{segment}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Int(i64),
    Float(f64),
    Duration(Duration),
    Bool(bool),
    Text(String),
}

impl Literal {
    /// Classifies a bare word. Quoted text is always [`Literal::Text`].
    fn classify(text: String, quoted: bool) -> Self {
        if quoted {
            return Literal::Text(text);
        }
        match text.as_str() {
            "true" => return Literal::Bool(true),
            "false" => return Literal::Bool(false),
            _ => {}
        }
        if let Ok(value) = text.parse::<i64>() {
            return Literal::Int(value);
        }
        if let Ok(value) = text.parse::<f64>() {
            return Literal::Float(value);
        }
        match parse_duration(&text) {
            Some(duration) => Literal::Duration(duration),
            None => Literal::Text(text),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Literal::Int(value) => Value::Int(*value),
            Literal::Float(value) => Value::Float(*value),
            Literal::Duration(value) => Value::Duration(*value),
            Literal::Bool(value) => Value::Bool(*value),
            Literal::Text(value) => Value::Text(value.clone()),
        }
    }
}

impl fmt::Display for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Literal::Int(value) => write!(f, "{value}"),
            Literal::Float(value) => write!(f, "{value}"),
            Literal::Duration(value) => write!(f, "{}ms", value.as_millis()),
            Literal::Bool(value) => write!(f, "{value}"),
            Literal::Text(value) => write!(f, "{value}"),
        }
    }
}

/// One side of a comparison.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Placeholder(Placeholder),
    Literal(Literal),
    /// `len(...)` - entry or character count.
    Len(Box<Operand>),
    /// `has(...)` - whether the selector resolved to anything.
    Has(Box<Operand>),
    /// `pat(...)` - `*` glob, right-hand side of `==`/`!=` only.
    Pattern(String),
    /// `any(...)` - set membership, right-hand side of `==`/`!=` only.
    Any(Vec<Literal>),
}

impl fmt::Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Operand::Placeholder(placeholder) => write!(f, "{placeholder}"),
            Operand::Literal(literal) => write!(f, "{literal}"),
            Operand::Len(inner) => write!(f, "len({inner})"),
            Operand::Has(inner) => write!(f, "has({inner})"),
            Operand::Pattern(pattern) => write!(f, "pat({pattern})"),
            Operand::Any(values) => {
                let rendered: Vec<String> = values.iter().map(Literal::to_string).collect();
                write!(f, "any({})", rendered.join(", "))
            }
        }
    }
}

impl Operand {
    fn resolve(&self, context: &CheckContext) -> Value {
        match self {
            Operand::Placeholder(placeholder) => resolve_placeholder(placeholder, context),
            Operand::Literal(literal) => literal.to_value(),
            Operand::Len(inner) => match inner.resolve(context).length() {
                Some(length) => Value::Int(length as i64),
                None => Value::Unknown,
            },
            // `has` answers an existence question, so a missing selector is
            // `false`, never `Unknown`.
            Operand::Has(inner) => Value::Bool(!inner.resolve(context).is_unknown()),
            // Validated at parse time to only ever sit on the right of ==/!=.
            Operand::Pattern(_) | Operand::Any(_) => Value::Unknown,
        }
    }

    fn collect_placeholders(&self, out: &mut Vec<PlaceholderKind>) {
        match self {
            Operand::Placeholder(placeholder) => {
                if !out.contains(&placeholder.kind) {
                    out.push(placeholder.kind);
                }
            }
            Operand::Len(inner) | Operand::Has(inner) => inner.collect_placeholders(out),
            _ => {}
        }
    }
}

/// Outcome of evaluating a [`Condition`]. `reason` is `None` when it passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub passed: bool,
    pub reason: Option<String>,
}

impl Evaluation {
    fn passed() -> Self {
        Self {
            passed: true,
            reason: None,
        }
    }

    fn failed(reason: impl Into<String>) -> Self {
        Self {
            passed: false,
            reason: Some(reason.into()),
        }
    }
}

/// A parsed condition: exactly one comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub left: Operand,
    pub comparator: Comparator,
    pub right: Operand,
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.left, self.comparator, self.right)
    }
}

impl Condition {
    /// Parses `source`, or reports the offending token.
    pub fn parse(source: &str) -> Result<Self, ParseError> {
        if source.len() > MAX_CONDITION_BYTES {
            return Err(ParseError {
                message: format!("condition is longer than {MAX_CONDITION_BYTES} bytes"),
                token: String::new(),
                offset: 0,
            });
        }
        let tokens = lex(source)?;
        Parser::new(&tokens, source).parse_condition()
    }

    /// Which placeholders this condition reads, so an executor only collects
    /// what it needs (e.g. no TLS handshake unless the cert is referenced).
    pub fn placeholders(&self) -> Vec<PlaceholderKind> {
        let mut out = Vec::new();
        self.left.collect_placeholders(&mut out);
        self.right.collect_placeholders(&mut out);
        out
    }

    pub fn evaluate(&self, context: &CheckContext) -> Evaluation {
        let left = self.left.resolve(context);
        match &self.right {
            Operand::Pattern(pattern) => self.evaluate_pattern(&left, pattern),
            Operand::Any(values) => self.evaluate_any(&left, values),
            right => self.evaluate_values(&left, &right.resolve(context)),
        }
    }

    fn unknown_left(&self) -> Evaluation {
        Evaluation::failed(format!("{} is unknown, so `{self}` cannot hold", self.left))
    }

    fn evaluate_pattern(&self, left: &Value, pattern: &str) -> Evaluation {
        let Some(text) = left.as_text() else {
            return self.unknown_left();
        };
        let matched = glob_matches(pattern, &text);
        let wanted = self.comparator == Comparator::Eq;
        if matched == wanted {
            Evaluation::passed()
        } else {
            Evaluation::failed(format!("`{self}` is false ({} = {text})", self.left))
        }
    }

    fn evaluate_any(&self, left: &Value, values: &[Literal]) -> Evaluation {
        if left.is_unknown() {
            return self.unknown_left();
        }
        let found = values
            .iter()
            .any(|literal| equals(left, &literal.to_value()));
        let wanted = self.comparator == Comparator::Eq;
        if found == wanted {
            Evaluation::passed()
        } else {
            Evaluation::failed(format!(
                "`{self}` is false ({} = {})",
                self.left,
                left.display()
            ))
        }
    }

    fn evaluate_values(&self, left: &Value, right: &Value) -> Evaluation {
        if left.is_unknown() {
            return self.unknown_left();
        }
        if right.is_unknown() {
            return Evaluation::failed(format!(
                "{} is unknown, so `{self}` cannot hold",
                self.right
            ));
        }
        let holds = match self.comparator {
            Comparator::Eq => equals(left, right),
            Comparator::Ne => !equals(left, right),
            ordering => {
                let (Some(a), Some(b)) = (left.as_number(), right.as_number()) else {
                    return Evaluation::failed(format!(
                        "`{self}` compares non-numeric values ({} vs {})",
                        left.display(),
                        right.display()
                    ));
                };
                match ordering {
                    Comparator::Lt => a < b,
                    Comparator::Le => a <= b,
                    Comparator::Gt => a > b,
                    Comparator::Ge => a >= b,
                    // Equality comparators return above.
                    Comparator::Eq | Comparator::Ne => false,
                }
            }
        };
        if holds {
            Evaluation::passed()
        } else {
            Evaluation::failed(format!(
                "`{self}` is false ({} = {})",
                self.left,
                left.display()
            ))
        }
    }
}

fn equals(left: &Value, right: &Value) -> bool {
    if let (Some(a), Some(b)) = (left.as_number(), right.as_number()) {
        return a == b;
    }
    match (left.as_text(), right.as_text()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn resolve_placeholder(placeholder: &Placeholder, context: &CheckContext) -> Value {
    match placeholder.kind {
        PlaceholderKind::Status => context
            .status
            .map_or(Value::Unknown, |status| Value::Int(i64::from(status))),
        PlaceholderKind::ResponseTime => context
            .response_time
            .map_or(Value::Unknown, Value::Duration),
        PlaceholderKind::Ip => context
            .ip
            .map_or(Value::Unknown, |ip| Value::Text(ip.to_string())),
        PlaceholderKind::Connected => context.connected.map_or(Value::Unknown, Value::Bool),
        PlaceholderKind::CertificateExpiration => context
            .certificate_expiration
            .map_or(Value::Unknown, Value::Duration),
        PlaceholderKind::DnsRcode => context
            .dns_rcode
            .clone()
            .map_or(Value::Unknown, Value::Text),
        PlaceholderKind::Body => resolve_body(&placeholder.path, context),
    }
}

fn resolve_body(path: &[PathSegment], context: &CheckContext) -> Value {
    if path.is_empty() {
        return match (&context.body, &context.body_json) {
            (Some(body), _) => Value::Text(body.clone()),
            (None, Some(json)) => Value::from_json(json.clone()),
            (None, None) => Value::Unknown,
        };
    }
    let Some(root) = &context.body_json else {
        return Value::Unknown;
    };
    let mut current = root;
    for segment in path {
        let next = match segment {
            PathSegment::Field(name) => current.get(name.as_str()),
            PathSegment::Index(index) => current.get(*index),
        };
        match next {
            Some(value) => current = value,
            None => return Value::Unknown,
        }
    }
    Value::from_json(current.clone())
}

/// `*` glob, matched with a linear two-pointer walk (no backtracking blowup).
fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = p;
            mark = t;
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if star != usize::MAX {
            p = star + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Go-style duration: `500ms`, `48h`, `1h45m30s`, `1.5h`.
fn parse_duration(text: &str) -> Option<Duration> {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    let mut total = 0f64;
    let mut parsed_any = false;
    while index < chars.len() {
        let start = index;
        while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '.') {
            index += 1;
        }
        if index == start {
            return None;
        }
        let magnitude: f64 = chars[start..index]
            .iter()
            .collect::<String>()
            .parse()
            .ok()?;
        let unit_start = index;
        while index < chars.len() && chars[index].is_ascii_alphabetic() {
            index += 1;
        }
        let nanos_per_unit = match chars[unit_start..index].iter().collect::<String>().as_str() {
            "ns" => 1f64,
            "us" => 1_000f64,
            "ms" => 1_000_000f64,
            "s" => 1_000_000_000f64,
            "m" => 60f64 * 1_000_000_000f64,
            "h" => 3_600f64 * 1_000_000_000f64,
            _ => return None,
        };
        total += magnitude * nanos_per_unit;
        parsed_any = true;
    }
    if !parsed_any || !total.is_finite() || total < 0.0 {
        return None;
    }
    Some(Duration::from_nanos(total as u64))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    LBracket,
    RBracket,
    LParen,
    RParen,
    Comma,
    Dot,
    Compare(Comparator),
    Word,
    /// A double-quoted literal; `text` holds the unquoted contents.
    Quoted,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    text: String,
    start: usize,
    end: usize,
}

fn is_delimiter(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '[' | ']' | '(' | ')' | ',' | '.' | '=' | '!' | '<' | '>' | '"'
        )
}

fn lex(source: &str) -> Result<Vec<Token>, ParseError> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        let start = index;
        let punctuation = match ch {
            '[' => Some(TokenKind::LBracket),
            ']' => Some(TokenKind::RBracket),
            '(' => Some(TokenKind::LParen),
            ')' => Some(TokenKind::RParen),
            ',' => Some(TokenKind::Comma),
            '.' => Some(TokenKind::Dot),
            _ => None,
        };
        if let Some(kind) = punctuation {
            index += 1;
            tokens.push(Token {
                kind,
                text: ch.to_string(),
                start,
                end: index,
            });
            continue;
        }
        if matches!(ch, '=' | '!' | '<' | '>') {
            let next = chars.get(index + 1).copied();
            let (comparator, width) = match (ch, next) {
                ('=', Some('=')) => (Comparator::Eq, 2),
                ('!', Some('=')) => (Comparator::Ne, 2),
                ('<', Some('=')) => (Comparator::Le, 2),
                ('>', Some('=')) => (Comparator::Ge, 2),
                ('<', _) => (Comparator::Lt, 1),
                ('>', _) => (Comparator::Gt, 1),
                _ => {
                    return Err(ParseError {
                        message: format!("`{ch}` is not a comparator; use == or !="),
                        token: ch.to_string(),
                        offset: start,
                    })
                }
            };
            index += width;
            tokens.push(Token {
                kind: TokenKind::Compare(comparator),
                text: chars[start..index].iter().collect(),
                start,
                end: index,
            });
            continue;
        }
        if ch == '"' {
            index += 1;
            let content_start = index;
            while index < chars.len() && chars[index] != '"' {
                index += 1;
            }
            if index >= chars.len() {
                return Err(ParseError {
                    message: "unterminated quoted value".into(),
                    token: chars[start..].iter().collect(),
                    offset: start,
                });
            }
            let text: String = chars[content_start..index].iter().collect();
            index += 1;
            tokens.push(Token {
                kind: TokenKind::Quoted,
                text,
                start,
                end: index,
            });
            continue;
        }
        while index < chars.len() && !is_delimiter(chars[index]) {
            index += 1;
        }
        tokens.push(Token {
            kind: TokenKind::Word,
            text: chars[start..index].iter().collect(),
            start,
            end: index,
        });
    }
    Ok(tokens)
}

struct Parser<'a> {
    tokens: &'a [Token],
    position: usize,
    source_len: usize,
    /// Function calls currently open.
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token], source: &'a str) -> Self {
        Self {
            tokens,
            position: 0,
            source_len: source.chars().count(),
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.position)
    }

    fn advance(&mut self) -> Option<&'a Token> {
        let token = self.tokens.get(self.position);
        if token.is_some() {
            self.position += 1;
        }
        token
    }

    fn advance_if(&mut self, kind: &TokenKind) -> Option<&'a Token> {
        let token = self.tokens.get(self.position)?;
        if token.kind == *kind {
            self.position += 1;
            Some(token)
        } else {
            None
        }
    }

    fn error(&self, token: Option<&Token>, message: impl Into<String>) -> ParseError {
        match token {
            Some(token) => ParseError {
                message: message.into(),
                token: token.text.clone(),
                offset: token.start,
            },
            None => ParseError {
                message: message.into(),
                token: String::new(),
                offset: self.source_len,
            },
        }
    }

    fn expect(&mut self, kind: &TokenKind, message: &str) -> Result<&'a Token, ParseError> {
        match self.advance_if(kind) {
            Some(token) => Ok(token),
            None => Err(self.error(self.peek(), message)),
        }
    }

    fn parse_condition(&mut self) -> Result<Condition, ParseError> {
        let left = self.parse_operand()?;
        let comparator_token = self
            .advance()
            .ok_or_else(|| self.error(None, "expected a comparator (==, !=, <, <=, >, >=)"))?;
        let TokenKind::Compare(comparator) = comparator_token.kind else {
            return Err(self.error(
                Some(comparator_token),
                "expected a comparator (==, !=, <, <=, >, >=)",
            ));
        };
        let right = self.parse_operand()?;
        if let Some(token) = self.peek() {
            return Err(self.error(Some(token), "unexpected trailing input"));
        }
        if matches!(left, Operand::Pattern(_) | Operand::Any(_)) {
            return Err(self.error(
                self.tokens.first(),
                "pat(...) and any(...) may only appear on the right of a comparison",
            ));
        }
        if matches!(right, Operand::Pattern(_) | Operand::Any(_)) && !comparator.is_equality() {
            return Err(self.error(
                Some(comparator_token),
                "pat(...) and any(...) only support == and !=",
            ));
        }
        Ok(Condition {
            left,
            comparator,
            right,
        })
    }

    fn parse_operand(&mut self) -> Result<Operand, ParseError> {
        match self.peek() {
            Some(token) if token.kind == TokenKind::LBracket => {
                Ok(Operand::Placeholder(self.parse_placeholder()?))
            }
            Some(token) if token.kind == TokenKind::Word && self.starts_function(token) => {
                self.parse_function()
            }
            Some(_) => Ok(Operand::Literal(self.parse_literal()?)),
            None => Err(self.error(None, "expected a value")),
        }
    }

    /// A function is a known name immediately followed by `(`.
    fn starts_function(&self, token: &Token) -> bool {
        if !matches!(token.text.as_str(), "len" | "has" | "pat" | "any") {
            return false;
        }
        self.tokens
            .get(self.position + 1)
            .is_some_and(|next| next.kind == TokenKind::LParen && next.start == token.end)
    }

    fn parse_placeholder(&mut self) -> Result<Placeholder, ParseError> {
        let open = self.expect(&TokenKind::LBracket, "expected '['")?;
        let Some(name) = self.advance_if(&TokenKind::Word) else {
            return Err(self.error(self.peek(), "expected a placeholder name"));
        };
        let kind = PlaceholderKind::parse(&name.text).ok_or_else(|| {
            self.error(Some(name), format!("unknown placeholder '[{}]'", name.text))
        })?;
        let close = self.expect(&TokenKind::RBracket, "expected ']'")?;
        let mut path = Vec::new();
        let mut previous_end = close.end;
        while let Some(token) = self.peek() {
            if token.start != previous_end {
                break;
            }
            match token.kind {
                TokenKind::Dot => {
                    self.advance();
                    let Some(field) = self.advance_if(&TokenKind::Word) else {
                        return Err(self.error(self.peek(), "expected a field name after '.'"));
                    };
                    previous_end = field.end;
                    path.push(PathSegment::Field(field.text.clone()));
                }
                TokenKind::LBracket => {
                    self.advance();
                    let Some(index_token) = self.advance_if(&TokenKind::Word) else {
                        return Err(self.error(self.peek(), "expected an array index"));
                    };
                    let index: usize = index_token.text.parse().map_err(|_| {
                        self.error(Some(index_token), "array index must be a whole number")
                    })?;
                    let closing = self.expect(&TokenKind::RBracket, "expected ']'")?;
                    previous_end = closing.end;
                    path.push(PathSegment::Index(index));
                }
                _ => break,
            }
        }
        if !path.is_empty() && kind != PlaceholderKind::Body {
            return Err(self.error(
                Some(open),
                format!("only [BODY] supports selectors, not [{}]", kind.as_str()),
            ));
        }
        Ok(Placeholder { kind, path })
    }

    fn parse_function(&mut self) -> Result<Operand, ParseError> {
        let Some(name) = self.advance() else {
            return Err(self.error(None, "expected a function name"));
        };
        self.expect(&TokenKind::LParen, "expected '('")?;
        if self.depth == MAX_CONDITION_DEPTH {
            return Err(self.error(
                Some(name),
                format!("functions are nested more than {MAX_CONDITION_DEPTH} deep"),
            ));
        }
        self.depth += 1;
        let operand = match name.text.as_str() {
            "len" => Operand::Len(Box::new(self.parse_operand()?)),
            "has" => Operand::Has(Box::new(self.parse_operand()?)),
            "pat" => Operand::Pattern(self.parse_literal()?.to_string()),
            "any" => {
                let mut values = vec![self.parse_literal()?];
                while self
                    .peek()
                    .is_some_and(|token| token.kind == TokenKind::Comma)
                {
                    self.advance();
                    values.push(self.parse_literal()?);
                }
                Operand::Any(values)
            }
            _ => return Err(self.error(Some(name), "unknown function")),
        };
        self.expect(&TokenKind::RParen, "expected ')'")?;
        self.depth -= 1;
        Ok(operand)
    }

    /// Joins tokens that are adjacent in the source, so `example.com` and
    /// `0.01` survive the lexer splitting on `.`.
    fn parse_literal(&mut self) -> Result<Literal, ParseError> {
        let first = self
            .advance()
            .ok_or_else(|| self.error(None, "expected a value"))?;
        if first.kind == TokenKind::Quoted {
            return Ok(Literal::classify(first.text.clone(), true));
        }
        if !matches!(first.kind, TokenKind::Word | TokenKind::Dot) {
            return Err(self.error(Some(first), "expected a value"));
        }
        let mut text = first.text.clone();
        let mut end = first.end;
        while let Some(token) = self.peek() {
            if token.start != end || !matches!(token.kind, TokenKind::Word | TokenKind::Dot) {
                break;
            }
            text.push_str(&token.text);
            end = token.end;
            self.advance();
        }
        Ok(Literal::classify(text, false))
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn parse(source: &str) -> Condition {
        Condition::parse(source).unwrap_or_else(|err| panic!("{source} should parse: {err}"))
    }

    fn http_context() -> CheckContext {
        CheckContext {
            status: Some(200),
            response_time: Some(Duration::from_millis(120)),
            ip: Some(Ipv4Addr::new(93, 184, 216, 34).into()),
            connected: Some(true),
            certificate_expiration: Some(Duration::from_secs(30 * 24 * 3600)),
            ..CheckContext::new()
        }
        .with_body(r#"{"status":"healthy","servers":[{"id":1},{"id":2}],"rate":0.004}"#)
    }

    /// The plan's four named conditions plus the DNS and JSON-path cases.
    #[test]
    fn nesting_and_length_are_limited() {
        let nested =
            |depth: usize| format!("{}[BODY]{} > 0", "len(".repeat(depth), ")".repeat(depth));
        assert!(Condition::parse(&nested(MAX_CONDITION_DEPTH)).is_ok());
        let err = Condition::parse(&nested(MAX_CONDITION_DEPTH + 1)).expect_err("too deep");
        assert!(err.message.contains("nested"), "{err}");

        for open in ["len(", "has("] {
            let err = Condition::parse(&open.repeat(5_000)).expect_err("too long");
            assert!(err.message.contains("longer"), "{err}");
            let within = open.repeat(MAX_CONDITION_BYTES / open.len());
            let err = Condition::parse(&within).expect_err("too deep");
            assert!(err.message.contains("nested"), "{err}");
        }

        let body = |length: usize| format!("[BODY] == {}", "a".repeat(length - 10));
        assert!(Condition::parse(&body(MAX_CONDITION_BYTES)).is_ok());
        assert!(Condition::parse(&body(MAX_CONDITION_BYTES + 1)).is_err());
    }

    #[test]
    fn accepts_the_documented_condition_table() {
        let context = http_context();
        let dns = CheckContext {
            dns_rcode: Some("NOERROR".into()),
            ip: Some(Ipv4Addr::new(1, 1, 1, 1).into()),
            ..CheckContext::new()
        };
        let cases: &[(&str, &CheckContext, bool)] = &[
            ("[STATUS] == 200", &context, true),
            ("[STATUS] == 404", &context, false),
            ("[STATUS] < 300", &context, true),
            ("[RESPONSE_TIME] < 500", &context, true),
            ("[RESPONSE_TIME] > 500", &context, false),
            ("[CERTIFICATE_EXPIRATION] > 168h", &context, true),
            ("[CERTIFICATE_EXPIRATION] > 8760h", &context, false),
            ("[DNS_RCODE] == NOERROR", &dns, true),
            ("[DNS_RCODE] == NXDOMAIN", &dns, false),
            ("[BODY].status == healthy", &context, true),
            ("[BODY].status == degraded", &context, false),
            ("[BODY].servers[1].id == 2", &context, true),
            ("[BODY].rate < 0.01", &context, true),
            ("len([BODY].servers) == 2", &context, true),
            ("len([BODY].servers) > 5", &context, false),
            ("has([BODY].errors) == false", &context, true),
            ("has([BODY].status) == true", &context, true),
            ("[STATUS] == any(200, 429)", &context, true),
            ("[STATUS] == any(301, 302)", &context, false),
            ("[BODY].status == pat(heal*)", &context, true),
            ("[BODY].status != pat(degr*)", &context, true),
            ("[CONNECTED] == true", &context, true),
            ("[IP] == 93.184.216.34", &context, true),
        ];
        for (source, context, expected) in cases {
            let evaluation = parse(source).evaluate(context);
            assert_eq!(
                evaluation.passed, *expected,
                "`{source}` should be {expected}: {:?}",
                evaluation.reason
            );
            assert_eq!(evaluation.reason.is_none(), *expected);
        }
    }

    #[test]
    fn rejects_malformed_conditions_naming_the_offending_token() {
        let cases: &[(&str, &str)] = &[
            ("[STATUS] = 200", "="),
            ("[BOGUS] == 200", "BOGUS"),
            ("[STATUS] 200", "200"),
            ("[STATUS] ==", ""),
            ("[STATUS", ""),
            ("[STATUS] == 200 == 300", "=="),
            ("[STATUS].field == 200", "["),
            ("[BODY]. == 1", "=="),
            ("[BODY][x] == 1", "x"),
            ("[STATUS] < any(1, 2)", "<"),
            ("any(1, 2) == [STATUS]", "any"),
            (r#"[BODY] == "unterminated"#, "\"unterminated"),
        ];
        for (source, expected_token) in cases {
            let err = Condition::parse(source).expect_err(&format!("`{source}` should not parse"));
            assert_eq!(
                err.token, *expected_token,
                "`{source}` should blame '{expected_token}' but said: {err}"
            );
            assert!(!err.message.is_empty());
        }
    }

    #[test]
    fn unknown_observations_fail_the_condition_instead_of_comparing_against_zero() {
        let empty = CheckContext::new();
        let evaluation = parse("[STATUS] == 0").evaluate(&empty);
        assert!(!evaluation.passed);
        assert!(evaluation.reason.unwrap().contains("[STATUS] is unknown"));

        // A body that is not JSON cannot satisfy a selector.
        let text_body = CheckContext::new().with_body("pong");
        assert!(!parse("[BODY].status == ok").evaluate(&text_body).passed);
        assert!(parse("[BODY] == pong").evaluate(&text_body).passed);

        // `has` answers existence, so it stays false rather than unknown.
        assert!(parse("has([BODY].status) == false").evaluate(&empty).passed);
        assert!(!parse("len([BODY].servers) > 0").evaluate(&empty).passed);
    }

    #[test]
    fn durations_parse_and_compare_in_milliseconds() {
        assert_eq!(parse_duration("48h"), Some(Duration::from_secs(48 * 3600)));
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(
            parse_duration("1h45m30s"),
            Some(Duration::from_secs(3600 + 45 * 60 + 30))
        );
        assert_eq!(parse_duration("1.5h"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("168"), None, "a unit is required");
        assert_eq!(parse_duration("banana"), None);

        // `[RESPONSE_TIME] < 500` means 500 milliseconds (Gatus rule).
        let context = CheckContext {
            response_time: Some(Duration::from_millis(499)),
            ..CheckContext::new()
        };
        assert!(parse("[RESPONSE_TIME] < 500").evaluate(&context).passed);
        assert!(parse("[RESPONSE_TIME] < 500ms").evaluate(&context).passed);
    }

    #[test]
    fn glob_matches_only_with_star_wildcards() {
        assert!(glob_matches("heal*", "healthy"));
        assert!(glob_matches("*thy", "healthy"));
        assert!(glob_matches("*eal*", "healthy"));
        assert!(glob_matches("healthy", "healthy"));
        assert!(glob_matches("*", "anything"));
        assert!(!glob_matches("heal", "healthy"));
        assert!(!glob_matches("sick*", "healthy"));
        // No regex: `.` and `+` are literal characters.
        assert!(glob_matches("a.b", "a.b"));
        assert!(!glob_matches("a.b", "axb"));
    }

    #[test]
    fn placeholders_report_what_an_executor_must_collect() {
        assert_eq!(
            parse("[CERTIFICATE_EXPIRATION] > 168h").placeholders(),
            vec![PlaceholderKind::CertificateExpiration]
        );
        assert_eq!(
            parse("len([BODY].servers) > 0").placeholders(),
            vec![PlaceholderKind::Body]
        );
        assert_eq!(parse("[STATUS] == any(200, 204)").placeholders().len(), 1);
    }

    #[test]
    fn conditions_render_back_to_readable_text_for_incident_summaries() {
        for source in [
            "[STATUS] == 200",
            "[RESPONSE_TIME] < 500",
            "[BODY].servers[1].id == 2",
            "len([BODY].servers) == 2",
            "[STATUS] == any(200, 429)",
        ] {
            assert_eq!(parse(source).to_string(), source);
        }
    }
}
