//! Pure offline domain model, three-file persistence, and typed command engine for Netloom.

#![warn(clippy::missing_errors_doc)]

pub mod engine;
pub mod erc;
pub mod error;
pub mod export;
pub mod id;
pub mod ipc;
pub mod model;
pub(crate) mod path_safety;
pub mod persistence;
pub mod projection;
pub mod protocol;
pub mod symbol;
pub mod viewport;
