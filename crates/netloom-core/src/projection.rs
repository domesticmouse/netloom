//! Derived `:memory:` SQLite read projection (`blocks`, `components`, `units`, `pins`,
//! `nets`, `erc_waivers`, `review_pins`, `sourcing`) per ADR-0003.
//!
//! Strongly typed Rust `Circuit` structs remain the sole authoritative write model.
//! `CircuitProjection` mirrors that state into an in-memory SQLite database synced atomically
//! on load and after every mutation, enforcing strict read-only execution on all user queries.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, params};

use crate::error::{CoreError, QueryError};
use crate::model::{Circuit, PinState, ReviewTarget};
use crate::protocol::{QueryResult, QueryValue};

const SCHEMA_SQL: &str = r"
CREATE TABLE blocks (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    parent_block TEXT,
    description TEXT
);

CREATE TABLE components (
    id TEXT PRIMARY KEY,
    refdes TEXT NOT NULL UNIQUE,
    symbol_id TEXT NOT NULL,
    value TEXT NOT NULL,
    footprint TEXT,
    assembly_bucket TEXT NOT NULL
);

CREATE TABLE sourcing (
    component_id TEXT PRIMARY KEY,
    refdes TEXT NOT NULL UNIQUE,
    lcsc TEXT,
    mpn TEXT,
    manufacturer TEXT,
    vendor TEXT,
    vendor_sku TEXT,
    product_url TEXT,
    datasheet_url TEXT,
    datasheet_path TEXT,
    notes TEXT
);

CREATE TABLE units (
    id TEXT PRIMARY KEY,
    component_id TEXT NOT NULL,
    refdes TEXT NOT NULL,
    unit_number INTEGER NOT NULL,
    name TEXT,
    block TEXT
);

CREATE TABLE pins (
    component_id TEXT NOT NULL,
    refdes TEXT NOT NULL,
    unit_id TEXT NOT NULL,
    unit_number INTEGER NOT NULL,
    number TEXT NOT NULL,
    name TEXT NOT NULL,
    electrical_type TEXT NOT NULL,
    state TEXT NOT NULL,
    net TEXT,
    PRIMARY KEY (component_id, number)
);

CREATE TABLE nets (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    net_class TEXT,
    power_rail_drive TEXT
);

CREATE TABLE erc_waivers (
    id TEXT PRIMARY KEY,
    rule TEXT NOT NULL,
    target TEXT NOT NULL,
    rationale TEXT NOT NULL,
    author TEXT
);

CREATE TABLE review_pins (
    id TEXT PRIMARY KEY,
    target_kind TEXT NOT NULL,
    target_id TEXT,
    target_pin_number TEXT,
    owner TEXT,
    resolved INTEGER NOT NULL,
    orphaned INTEGER NOT NULL,
    message_count INTEGER NOT NULL,
    messages_json TEXT NOT NULL
);

CREATE INDEX idx_components_bucket ON components(assembly_bucket);
CREATE INDEX idx_units_component ON units(component_id);
CREATE INDEX idx_units_block ON units(block);
CREATE INDEX idx_pins_unit ON pins(unit_id);
CREATE INDEX idx_pins_net ON pins(net);
CREATE INDEX idx_pins_state ON pins(state);
";

/// Derived in-memory SQLite read projection synchronized from an authoritative `Circuit`.
pub struct CircuitProjection {
    conn: Connection,
    synced_revision: Option<u64>,
}

impl std::fmt::Debug for CircuitProjection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CircuitProjection")
            .field("synced_revision", &self.synced_revision)
            .finish_non_exhaustive()
    }
}

impl CircuitProjection {
    /// Creates an empty `:memory:` SQLite projection with the canonical 8-table schema
    /// and enables `PRAGMA query_only = ON`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Query`] if opening the in-memory SQLite database or applying the
    /// schema/pragma statements fails.
    pub fn new() -> Result<Self, CoreError> {
        let conn = Connection::open_in_memory().map_err(QueryError::sqlite)?;
        conn.execute_batch(SCHEMA_SQL).map_err(QueryError::sqlite)?;
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(QueryError::sqlite)?;
        Ok(Self {
            conn,
            synced_revision: None,
        })
    }

    /// Creates a `:memory:` SQLite projection and atomically syncs it from `circuit`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Query`] if initializing SQLite or synchronizing `circuit` fails.
    pub fn from_circuit(circuit: &Circuit) -> Result<Self, CoreError> {
        let mut proj = Self::new()?;
        proj.sync(circuit)?;
        Ok(proj)
    }

    /// Returns the Circuit revision most recently synced into this projection, if any.
    pub const fn synced_revision(&self) -> Option<u64> {
        self.synced_revision
    }

    /// Atomically synchronizes all 8 projection tables from `circuit` inside a single
    /// SQLite transaction, restoring `PRAGMA query_only = ON` before returning.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Query`] if toggling `query_only`, serializing review pin messages, or
    /// executing the SQLite transaction fails.
    pub fn sync(&mut self, circuit: &Circuit) -> Result<(), CoreError> {
        self.conn
            .execute_batch("PRAGMA query_only = OFF;")
            .map_err(QueryError::sqlite)?;

        let sync_result = (|| -> Result<(), CoreError> {
            let tx = self.conn.transaction().map_err(QueryError::sqlite)?;
            sync_transaction(&tx, circuit)?;
            tx.commit().map_err(QueryError::sqlite)?;
            Ok(())
        })();

        // Always restore read-only protection even if syncing failed.
        let restore_result = self
            .conn
            .execute_batch("PRAGMA query_only = ON;")
            .map_err(|err| CoreError::from(QueryError::sqlite(err)));

        sync_result?;
        restore_result?;
        self.synced_revision = Some(circuit.revision);
        Ok(())
    }

    /// Executes a strictly read-only SQL query against the derived projection.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::ReadOnly`] for multi-statement SQL or non-read-only statements
    /// (DML/DDL/PRAGMA/ATTACH/transaction control/CTE mutations), and [`CoreError::Query`] for
    /// empty SQL, syntax errors, or SQLite execution failures.
    pub fn query(&self, sql: &str) -> Result<QueryResult, CoreError> {
        let trimmed = sql.trim();
        if trimmed.is_empty() {
            return Err(QueryError::invalid_sql("SQL query cannot be empty").into());
        }

        validate_leading_keyword(trimmed)?;

        let mut stmt = self.conn.prepare(trimmed).map_err(|err| match err {
            rusqlite::Error::MultipleStatement => CoreError::ReadOnly(
                "multiple SQL statements are not permitted in read-only queries".into(),
            ),
            other => CoreError::from(QueryError::sqlite(other)),
        })?;

        if !stmt.readonly() {
            return Err(CoreError::ReadOnly(
                "SQL statement is not read-only; mutations must go through `batch`".into(),
            ));
        }

        let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let col_count = columns.len();

        let mut rows = Vec::new();
        let mut cursor = stmt.query([]).map_err(QueryError::sqlite)?;
        while let Some(row) = cursor.next().map_err(QueryError::sqlite)? {
            let mut values = Vec::with_capacity(col_count);
            for idx in 0..col_count {
                let raw = row.get_ref(idx).map_err(QueryError::sqlite)?;
                values.push(convert_value(raw));
            }
            rows.push(values);
        }

        let row_count = rows.len();
        Ok(QueryResult {
            columns,
            rows,
            row_count,
        })
    }
}

fn sync_transaction(tx: &Transaction<'_>, circuit: &Circuit) -> Result<(), CoreError> {
    tx.execute_batch(
        "DELETE FROM pins;
         DELETE FROM units;
         DELETE FROM sourcing;
         DELETE FROM components;
         DELETE FROM blocks;
         DELETE FROM nets;
         DELETE FROM erc_waivers;
         DELETE FROM review_pins;",
    )
    .map_err(QueryError::sqlite)?;

    sync_blocks(tx, circuit)?;
    sync_components(tx, circuit)?;
    sync_nets(tx, circuit)?;
    sync_erc_waivers(tx, circuit)?;
    sync_review_pins(tx, circuit)?;
    Ok(())
}

fn sync_blocks(tx: &Transaction<'_>, circuit: &Circuit) -> Result<(), CoreError> {
    let mut stmt = tx
        .prepare("INSERT INTO blocks (id, name, parent_block, description) VALUES (?1, ?2, ?3, ?4)")
        .map_err(QueryError::sqlite)?;
    for b in &circuit.blocks {
        stmt.execute(params![b.id, b.name, b.parent_block, b.description])
            .map_err(QueryError::sqlite)?;
    }
    Ok(())
}

fn sync_components(tx: &Transaction<'_>, circuit: &Circuit) -> Result<(), CoreError> {
    let mut comp_stmt = tx
        .prepare(
            "INSERT INTO components (id, refdes, symbol_id, value, footprint, assembly_bucket)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(QueryError::sqlite)?;
    let mut src_stmt = tx
        .prepare(
            "INSERT INTO sourcing (
                component_id, refdes, lcsc, mpn, manufacturer, vendor, vendor_sku,
                product_url, datasheet_url, datasheet_path, notes
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .map_err(QueryError::sqlite)?;
    let mut unit_stmt = tx
        .prepare(
            "INSERT INTO units (id, component_id, refdes, unit_number, name, block)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(QueryError::sqlite)?;
    let mut pin_stmt = tx
        .prepare(
            "INSERT INTO pins (
                component_id, refdes, unit_id, unit_number, number, name,
                electrical_type, state, net
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .map_err(QueryError::sqlite)?;

    for comp in &circuit.components {
        comp_stmt
            .execute(params![
                comp.id,
                comp.refdes,
                comp.symbol_id,
                comp.value,
                comp.footprint,
                comp.assembly_bucket.as_str(),
            ])
            .map_err(QueryError::sqlite)?;

        let s = &comp.sourcing;
        src_stmt
            .execute(params![
                comp.id,
                comp.refdes,
                s.lcsc,
                s.mpn,
                s.manufacturer,
                s.vendor,
                s.vendor_sku,
                s.product_url,
                s.datasheet_url,
                s.datasheet_path,
                s.notes,
            ])
            .map_err(QueryError::sqlite)?;

        for unit in &comp.units {
            unit_stmt
                .execute(params![
                    unit.id,
                    comp.id,
                    comp.refdes,
                    i64::from(unit.unit_number),
                    unit.name,
                    unit.block,
                ])
                .map_err(QueryError::sqlite)?;

            for pin in &unit.pins {
                let (state_str, net_name) = match &pin.state {
                    PinState::Floating => ("floating", None),
                    PinState::Connected { net } => ("connected", Some(net.as_str())),
                    PinState::NoConnect => ("no_connect", None),
                };
                pin_stmt
                    .execute(params![
                        comp.id,
                        comp.refdes,
                        unit.id,
                        i64::from(unit.unit_number),
                        pin.number,
                        pin.name,
                        pin.electrical_type.as_str(),
                        state_str,
                        net_name,
                    ])
                    .map_err(QueryError::sqlite)?;
            }
        }
    }
    Ok(())
}

fn sync_nets(tx: &Transaction<'_>, circuit: &Circuit) -> Result<(), CoreError> {
    let mut stmt = tx
        .prepare(
            "INSERT INTO nets (id, name, net_class, power_rail_drive)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .map_err(QueryError::sqlite)?;
    for net in &circuit.nets {
        let power_rail_drive = net.power_rail.map(|pr| pr.drive.as_str());
        stmt.execute(params![net.id, net.name, net.net_class, power_rail_drive])
            .map_err(QueryError::sqlite)?;
    }
    Ok(())
}

fn sync_erc_waivers(tx: &Transaction<'_>, circuit: &Circuit) -> Result<(), CoreError> {
    let mut stmt = tx
        .prepare(
            "INSERT INTO erc_waivers (id, rule, target, rationale, author)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .map_err(QueryError::sqlite)?;
    for w in &circuit.erc_waivers {
        stmt.execute(params![w.id, w.rule, w.target, w.rationale, w.author])
            .map_err(QueryError::sqlite)?;
    }
    Ok(())
}

fn sync_review_pins(tx: &Transaction<'_>, circuit: &Circuit) -> Result<(), CoreError> {
    let mut stmt = tx
        .prepare(
            "INSERT INTO review_pins (
                id, target_kind, target_id, target_pin_number, owner,
                resolved, orphaned, message_count, messages_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .map_err(QueryError::sqlite)?;
    for rp in &circuit.review_pins {
        let (target_kind, target_id, target_pin_number) = match &rp.target {
            ReviewTarget::Circuit => ("circuit", None, None),
            ReviewTarget::Block { id } => ("block", Some(id.as_str()), None),
            ReviewTarget::Component { id } => ("component", Some(id.as_str()), None),
            ReviewTarget::Unit { id } => ("unit", Some(id.as_str()), None),
            ReviewTarget::Pin {
                component_id,
                pin_number,
            } => (
                "pin",
                Some(component_id.as_str()),
                Some(pin_number.as_str()),
            ),
            ReviewTarget::Net { id } => ("net", Some(id.as_str()), None),
        };
        let messages_json = serde_json::to_string(&rp.messages).map_err(QueryError::json)?;
        let message_count = i64::try_from(rp.messages.len()).map_err(QueryError::int_overflow)?;
        stmt.execute(params![
            rp.id,
            target_kind,
            target_id,
            target_pin_number,
            rp.owner,
            i64::from(rp.resolved),
            i64::from(rp.orphaned),
            message_count,
            messages_json,
        ])
        .map_err(QueryError::sqlite)?;
    }
    Ok(())
}

fn validate_leading_keyword(sql: &str) -> Result<(), CoreError> {
    let rest = skip_leading_ws_and_comments(sql);
    let keyword: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic() || *c == '_')
        .collect();
    if keyword.is_empty() {
        return Err(QueryError::invalid_sql(
            "SQL query must start with a read-only SELECT, WITH, VALUES, or EXPLAIN statement",
        )
        .into());
    }

    let upper = keyword.to_ascii_uppercase();
    if matches!(upper.as_str(), "SELECT" | "WITH" | "VALUES" | "EXPLAIN") {
        Ok(())
    } else {
        Err(CoreError::ReadOnly(format!(
            "statement starting with '{upper}' is not permitted; only read-only SELECT/WITH/VALUES/EXPLAIN queries are allowed"
        )))
    }
}

fn skip_leading_ws_and_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(after_line) = s.strip_prefix("--") {
            match after_line.find('\n') {
                Some(idx) => s = &after_line[idx + 1..],
                None => return "",
            }
        } else if let Some(after_block) = s.strip_prefix("/*") {
            match after_block.find("*/") {
                Some(idx) => s = &after_block[idx + 2..],
                None => return s,
            }
        } else {
            return s;
        }
    }
}

fn convert_value(raw: ValueRef<'_>) -> QueryValue {
    match raw {
        ValueRef::Null => QueryValue::Null,
        ValueRef::Integer(i) => QueryValue::Integer(i),
        ValueRef::Real(f) => QueryValue::Real(f),
        ValueRef::Text(bytes) => QueryValue::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => QueryValue::Blob(bytes.to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_leading_ws_and_comments_strips_line_and_block_comments_precisely() {
        assert_eq!(skip_leading_ws_and_comments("  -- c\nSELECT 1"), "SELECT 1");
        assert_eq!(
            skip_leading_ws_and_comments("  /* ab */SELECT 1"),
            "SELECT 1"
        );
    }
}
