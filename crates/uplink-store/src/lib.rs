//! SQLite (WAL mode) storage for raw and rollup collector data.
//!
//! [`Store`] is the single entry point: [`Store::open`] resolves a
//! [`StoreConfig`] (agent vs degraded location, see `config`), applies
//! migrations, and starts the single writer thread. From there, callers reach
//! typed, per-domain repositories (`Store::metrics()`, `Store::installs()`,
//! `Store::network()`, `Store::probes()`, `Store::alerts()`,
//! `Store::settings()`, `Store::app_identities()`) rather than writing SQL against the schema
//! directly - see the `repos` module.
//!
//! Background maintenance ([`rollup::RollupJob`], [`retention::RetentionJob`])
//! and the downsampled query API ([`query`], [`lttb`]) are exposed as
//! separate types so the agent process controls when/how often they run.

pub mod compact;
pub mod config;
mod error;
pub mod lttb;
pub mod query;
pub mod recovery;
pub mod repos;
pub mod retention;
pub mod rollup;
mod schema;
mod store;
#[cfg(test)]
mod test_support;
mod timeutil;
mod upgrade_copy;
pub mod writer;

mod pool;

pub use config::{StoreConfig, StoreMode};
pub use error::StoreError;
pub use query::{Point, RowQuery, TimeRange};
pub use store::Store;
pub use writer::StoreWriter;
