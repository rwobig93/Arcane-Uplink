//! Condition-based service checks (item 5-2).
//!
//! - [`dsl`] - the Gatus-style condition DSL: lexer, typed AST,
//!   recursive-descent parser and evaluator. No `eval`, no regex engine.
//! - [`context`] - [`CheckContext`], the observations one executed check
//!   produced, and [`Value`], the scalar the DSL compares. Anything not
//!   observed stays `None`/[`Value::Unknown`], never `0`.
//!
//! Destination validation and volume bounds live in
//! [`crate::net_guard`], shared with the agent's alert channels.
//!
//! Network execution deliberately lives outside this crate: `uplink-core` is
//! depended on by every other crate (including `uplink-collectors`, which must
//! keep cross-checking to Linux from Windows without a C toolchain), so no
//! TLS/HTTP dependency may be introduced here.

pub mod context;
pub mod dsl;

pub use context::{CheckContext, Value};
pub use dsl::{
    Comparator, Condition, Evaluation, Literal, Operand, ParseError, PathSegment, Placeholder,
    PlaceholderKind,
};
