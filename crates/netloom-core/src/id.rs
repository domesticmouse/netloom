//! Entity identifier generation using lowercase prefixed ULIDs.

use ulid::Ulid;

/// Generates a new sortable entity identifier with the given domain prefix
/// (for example, `cmp_01j...`, `blk_01j...`, `unt_01j...`, `net_01j...`).
pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", Ulid::generate().to_string().to_lowercase())
}
