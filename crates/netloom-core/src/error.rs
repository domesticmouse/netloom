//! Error types and structured protocol error codes for `netloom-core`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Machine-readable error codes returned in protocol error envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// Optimistic concurrency mismatch (`expected_revision != actual_revision`).
    Conflict,
    /// Referenced entity (Block, Component, Unit, Pin, or Net) could not be found.
    NotFound,
    /// Duplicate name/refdes or invalid domain operation.
    Validation,
    /// Attempted a mutating or non-read-only SQL statement against the read projection.
    ReadOnly,
    /// SQL query syntax, execution, or projection error.
    Query,
    /// Upstream network, HTTP transport, or catalog response error.
    Network,
    /// Upstream catalog or datasheet server rate-limited the request (HTTP 429).
    RateLimited,
    /// Running GUI instance has a different Circuit open than the target requested over IPC.
    CircuitMismatch,
    /// Local `AF_UNIX` IPC transport or server lifecycle failure.
    Ipc,
    /// Filesystem or serialization I/O failure.
    Io,
}

/// Opaque SQLite query and projection error preserving [`std::error::Error::source`].
#[derive(Debug, Error)]
#[error(transparent)]
pub struct QueryError(QueryErrorKind);

#[derive(Debug, Error)]
enum QueryErrorKind {
    #[error("{0}")]
    Sqlite(#[source] rusqlite::Error),
    #[error("{0}")]
    Json(#[source] serde_json::Error),
    #[error("{0}")]
    IntOverflow(#[source] std::num::TryFromIntError),
    #[error("{0}")]
    InvalidSql(String),
}

impl QueryError {
    pub(crate) const fn sqlite(err: rusqlite::Error) -> Self {
        Self(QueryErrorKind::Sqlite(err))
    }

    pub(crate) const fn json(err: serde_json::Error) -> Self {
        Self(QueryErrorKind::Json(err))
    }

    pub(crate) const fn int_overflow(err: std::num::TryFromIntError) -> Self {
        Self(QueryErrorKind::IntOverflow(err))
    }

    pub(crate) fn invalid_sql(msg: impl Into<String>) -> Self {
        Self(QueryErrorKind::InvalidSql(msg.into()))
    }
}

/// Opaque YAML serialization/deserialization error preserving [`std::error::Error::source`].
#[derive(Debug, Error)]
#[error("{0}")]
pub struct YamlError(#[source] serde_yaml_ng::Error);

impl YamlError {
    pub(crate) const fn new(err: serde_yaml_ng::Error) -> Self {
        Self(err)
    }
}

/// Domain and persistence errors for `netloom-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Optimistic concurrency conflict between expected and actual circuit revisions.
    #[error("revision conflict: expected {expected}, actual {actual}")]
    Conflict {
        /// Revision supplied by the caller.
        expected: u64,
        /// Current revision of the Circuit.
        actual: u64,
    },
    /// Referenced entity was not found.
    #[error("{kind} not found: {target}")]
    NotFound {
        /// Entity kind (e.g., `block`, `component`, `unit`, `pin`, `net`).
        kind: &'static str,
        /// Identifier or address that failed to resolve.
        target: String,
    },
    /// Domain validation error (duplicate refdes, unknown block, empty units, etc.).
    #[error("validation error: {0}")]
    Validation(String),
    /// Read-only enforcement rejected a mutating or disallowed SQL statement.
    #[error("read-only query violation: {0}")]
    ReadOnly(String),
    /// SQLite query or projection synchronization error.
    #[error("query error: {0}")]
    Query(#[from] QueryError),
    /// Filesystem I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// YAML serialization/deserialization error.
    #[error("YAML error: {0}")]
    Yaml(#[from] YamlError),
}

impl CoreError {
    /// Maps this error to its canonical structured `ErrorCode`.
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Conflict { .. } => ErrorCode::Conflict,
            Self::NotFound { .. } => ErrorCode::NotFound,
            Self::Validation(_) => ErrorCode::Validation,
            Self::ReadOnly(_) => ErrorCode::ReadOnly,
            Self::Query(_) => ErrorCode::Query,
            Self::Io(_) | Self::Yaml(_) => ErrorCode::Io,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn yaml_error_preserves_source_chain() {
        let raw = serde_yaml_ng::from_str::<serde_json::Value>(":\n  - [unterminated")
            .expect_err("invalid YAML must fail");
        let err = CoreError::from(YamlError::new(raw));
        assert_eq!(err.code(), ErrorCode::Io);
        let yaml_err = err.source().expect("CoreError::Yaml must expose YamlError");
        assert!(
            yaml_err.source().is_some(),
            "YamlError must expose underlying serde_yaml_ng::Error as source"
        );
    }

    #[test]
    fn query_error_preserves_source_for_wrapped_causes_and_none_for_invalid_sql() {
        let sqlite_raw = rusqlite::Error::InvalidQuery;
        let sqlite_core = CoreError::from(QueryError::sqlite(sqlite_raw));
        assert_eq!(sqlite_core.code(), ErrorCode::Query);
        let q = sqlite_core
            .source()
            .expect("CoreError::Query must expose QueryError");
        assert!(
            q.source().is_some(),
            "Sqlite variant must expose rusqlite::Error"
        );

        let json_raw =
            serde_json::from_str::<serde_json::Value>("{bad").expect_err("invalid JSON must fail");
        let json_core = CoreError::from(QueryError::json(json_raw));
        assert!(
            json_core
                .source()
                .and_then(std::error::Error::source)
                .is_some()
        );

        let overflow_raw = i64::try_from(u64::MAX).expect_err("u64::MAX overflows i64");
        let overflow_core = CoreError::from(QueryError::int_overflow(overflow_raw));
        assert!(
            overflow_core
                .source()
                .and_then(std::error::Error::source)
                .is_some()
        );

        let invalid_sql = CoreError::from(QueryError::invalid_sql("empty"));
        assert!(invalid_sql.source().is_some());
        assert!(
            invalid_sql
                .source()
                .and_then(std::error::Error::source)
                .is_none(),
            "InvalidSql has no underlying source"
        );
    }
}
