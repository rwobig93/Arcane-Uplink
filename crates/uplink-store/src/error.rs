//! Crate-wide error type. Every fallible public method in `uplink-store`
//! returns `Result<T, StoreError>`.

use thiserror::Error;

/// Errors returned by [`crate::Store`] and its repositories.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("migration error: {0}")]
    Migration(#[from] rusqlite_migration::Error),

    #[error("reader pool error: {0}")]
    Pool(#[from] r2d2::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("store writer is no longer running")]
    WriterClosed,

    #[error("batched write failed: {0}")]
    WriteFailed(String),

    #[error("missing environment variable: {0}")]
    MissingEnv(&'static str),

    #[error("could not determine a per-user data directory for degraded mode")]
    NoUserDataDirectory,

    /// The database was written by a newer build. Nothing is changed: a
    /// downgrade cannot undo migrations, so the newer version has to be
    /// installed again (or the data folder moved aside).
    #[error(
        "the database was written by a newer version of Arcane Uplink (schema {found}, this \
         version supports up to {supported}); install that version or newer, downgrading is \
         not supported"
    )]
    SchemaTooNew { found: u32, supported: u32 },

    /// The database is damaged and stays where it is, because its files could
    /// not be renamed.
    #[error("the database is damaged ({damage}) and could not be set aside: {source}")]
    NotSetAside {
        damage: String,
        #[source]
        source: std::io::Error,
    },

    /// The database is damaged and stays where it is, because as many damaged
    /// ones as allowed are kept already.
    #[error(
        "the database is damaged ({damage}) and {kept} damaged databases are already kept in its \
         folder; check the disk for errors, move the files named 'damaged' elsewhere and start \
         the service again"
    )]
    TooManyDamagedCopies { damage: String, kept: usize },
}

impl StoreError {
    /// Whether this is [`StoreError::SchemaTooNew`], a condition a restart
    /// cannot fix.
    pub fn is_schema_too_new(&self) -> bool {
        matches!(self, StoreError::SchemaTooNew { .. })
    }

    /// Whether the store stays closed until somebody acts, so starting again
    /// cannot help.
    pub fn needs_user_action(&self) -> bool {
        self.is_schema_too_new() || matches!(self, StoreError::TooManyDamagedCopies { .. })
    }

    /// Whether SQLite found the database file itself damaged. A lock, a
    /// permission error, a full disk or a failed read is not corruption.
    pub(crate) fn is_corruption(&self) -> bool {
        let err = match self {
            StoreError::Sqlite(err)
            | StoreError::Migration(rusqlite_migration::Error::RusqliteError { err, .. }) => err,
            _ => return false,
        };
        matches!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
        )
    }
}
