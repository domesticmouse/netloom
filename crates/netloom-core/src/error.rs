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
    Query(String),
    /// Filesystem I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// YAML serialization/deserialization error.
    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yaml_ng::Error),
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
