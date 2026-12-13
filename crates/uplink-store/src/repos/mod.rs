//! Typed repositories, one module per domain, so pillar agents (resources,
//! installs, network, reachability, alerting) consume a narrow, stable API
//! surface (`Store::<domain>()`) rather than writing SQL against the schema
//! directly.

pub mod alerts;
pub mod app_identity;
pub mod device_baseline;
pub mod events;
pub mod installs;
pub mod metrics;
pub mod network;
pub mod probes;
pub mod process_usage;
pub mod settings;

use std::net::IpAddr;

use rusqlite::types::Type;
use serde::de::DeserializeOwned;

/// Column decoding shared by repositories whose rows carry JSON or IP text.
pub(crate) struct ColumnCodec;

impl ColumnCodec {
    /// Decodes a JSON text column, reporting failures against column `idx`.
    pub(crate) fn json<T: DeserializeOwned>(idx: usize, text: &str) -> rusqlite::Result<T> {
        serde_json::from_str(text).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(err))
        })
    }

    /// Parses an optional IP address text column.
    pub(crate) fn ip(idx: usize, text: Option<String>) -> rusqlite::Result<Option<IpAddr>> {
        text.map(|text| {
            text.parse().map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(err))
            })
        })
        .transpose()
    }
}
