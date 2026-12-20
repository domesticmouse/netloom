//! Integration tests for Issue #3's `:memory:` SQLite read projection:
//! - Schema exposes all 8 tables (`blocks`, `components`, `units`, `pins`, `nets`,
//!   `erc_waivers`, `review_pins`, `sourcing`) derived strictly from `Circuit`
//! - Projection parity before and after `batch` mutations (add, rename, update, delete)
//! - Read-only enforcement rejecting DML, DDL, mutating PRAGMAs, and multi-statement SQL.

use netloom_core::engine::execute_with_projection;
use netloom_core::error::ErrorCode;
use netloom_core::model::{
    AssemblyBucket, Circuit, ErcWaiver, PinElectricalType, PowerRail, ReviewMessage, ReviewPin,
    ReviewTarget, Sourcing,
};
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    BatchOp, ExecutionMode, PinSpec, QueryValue, Request, ResponseData, UnitSpec,
};
use netloom_core::symbol::SymbolLibrary;

fn tl074_op() -> BatchOp {
    BatchOp::AddComponent {
        refdes: "U1".into(),
        symbol_id: "Amplifier_Operational:TL074".into(),
        value: "TL074".into(),
        footprint: Some("Package_SO:SOIC-14_3.9x8.7mm_P1.27mm".into()),
        assembly_bucket: AssemblyBucket::ExtendedSmd,
        sourcing: Sourcing {
            lcsc: Some("C6972".into()),
            mpn: Some("TL074CDR".into()),
            manufacturer: Some("Texas Instruments".into()),
            vendor: Some("LCSC".into()),
            vendor_sku: Some("C6972".into()),
            product_url: Some("https://www.lcsc.com/product-detail/C6972.html".into()),
            datasheet_url: Some("https://datasheet.lcsc.com/C6972.pdf".into()),
            datasheet_path: Some("datasheets/C6972.pdf".into()),
            notes: Some("Quad JFET op-amp".into()),
        },
        units: vec![
            UnitSpec {
                unit_number: 1,
                name: Some("A".into()),
                block: Some("input_preamp".into()),
                pins: vec![
                    PinSpec {
                        number: "3".into(),
                        name: "+".into(),
                        electrical_type: PinElectricalType::Input,
                    },
                    PinSpec {
                        number: "2".into(),
                        name: "-".into(),
                        electrical_type: PinElectricalType::Input,
                    },
                    PinSpec {
                        number: "1".into(),
                        name: "OUT".into(),
                        electrical_type: PinElectricalType::Output,
                    },
                ],
            },
            UnitSpec {
                unit_number: 5,
                name: Some("E".into()),
                block: Some("power_supply".into()),
                pins: vec![
                    PinSpec {
                        number: "4".into(),
                        name: "V+".into(),
                        electrical_type: PinElectricalType::PowerIn,
                    },
                    PinSpec {
                        number: "11".into(),
                        name: "V-".into(),
                        electrical_type: PinElectricalType::PowerIn,
                    },
                ],
            },
        ],
    }
}

fn jack_op() -> BatchOp {
    BatchOp::AddComponent {
        refdes: "J1".into(),
        symbol_id: "Connector_Audio:AudioJack2".into(),
        value: "PJ398SM".into(),
        footprint: Some("Connector_Audio:Jack_3.5mm".into()),
        assembly_bucket: AssemblyBucket::ManualTht,
        sourcing: Sourcing {
            vendor: Some("Thonk".into()),
            vendor_sku: Some("PJ398SM".into()),
            notes: Some("Eurorack jack".into()),
            ..Sourcing::default()
        },
        units: vec![UnitSpec {
            unit_number: 1,
            name: None,
            block: Some("input_preamp".into()),
            pins: vec![
                PinSpec {
                    number: "T".into(),
                    name: "TIP".into(),
                    electrical_type: PinElectricalType::Passive,
                },
                PinSpec {
                    number: "S".into(),
                    name: "SLEEVE".into(),
                    electrical_type: PinElectricalType::Passive,
                },
            ],
        }],
    }
}

fn build_initial_ops() -> Vec<BatchOp> {
    vec![
        BatchOp::AddBlock {
            name: "power_supply".into(),
            parent_block: None,
            description: Some("Dual +/-12V rail".into()),
        },
        BatchOp::AddBlock {
            name: "input_preamp".into(),
            parent_block: Some("power_supply".into()),
            description: Some("Input buffer stage".into()),
        },
        tl074_op(),
        jack_op(),
        BatchOp::AddNet {
            name: "PRE".into(),
            net_class: Some("Signal".into()),
            power_rail: None,
        },
        BatchOp::AddNet {
            name: "+12V".into(),
            net_class: Some("Power".into()),
            power_rail: Some(PowerRail {
                drive: netloom_core::model::PowerRailDrive::External,
            }),
        },
        BatchOp::AddNet {
            name: "GND".into(),
            net_class: Some("Power".into()),
            power_rail: Some(PowerRail {
                drive: netloom_core::model::PowerRailDrive::External,
            }),
        },
        BatchOp::ConnectPin {
            pin: "U1.3".into(),
            net: "PRE".into(),
        },
        BatchOp::ConnectPin {
            pin: "J1.T".into(),
            net: "PRE".into(),
        },
        BatchOp::ConnectPin {
            pin: "J1.S".into(),
            net: "GND".into(),
        },
        BatchOp::ConnectPin {
            pin: "U1.4".into(),
            net: "+12V".into(),
        },
        BatchOp::SetPinNoConnect { pin: "U1.2".into() },
    ]
}

#[test]
fn projection_exposes_all_eight_tables_derived_from_circuit() {
    let mut circuit = Circuit::new("envelope_follower");
    circuit.erc_waivers.push(ErcWaiver {
        id: "wvr_01test".into(),
        rule: "floating_pin".into(),
        target: "U1.1".into(),
        rationale: "Unused test output".into(),
        author: Some("brett".into()),
    });
    circuit.review_pins.push(ReviewPin {
        id: "rpn_01test".into(),
        target: ReviewTarget::Circuit,
        owner: Some("agy".into()),
        resolved: false,
        orphaned: false,
        messages: vec![ReviewMessage {
            author: "brett".into(),
            body: "Check input impedance".into(),
        }],
    });

    let mut symbols = SymbolLibrary::new();
    let mut projection = CircuitProjection::from_circuit(&circuit).expect("init projection");

    let batch_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: build_initial_ops(),
        },
        ExecutionMode::Ipc,
    );
    assert!(batch_resp.ok, "batch failed: {batch_resp:?}");
    assert_eq!(projection.synced_revision(), Some(1));

    assert_initial_schema_and_counts(&projection);
    assert_initial_joins(&projection);
}

fn assert_initial_schema_and_counts(projection: &CircuitProjection) {
    let tables = projection
        .query("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .expect("list tables");
    let table_names: Vec<&str> = tables
        .rows
        .iter()
        .map(|r| match &r[0] {
            QueryValue::Text(s) => s.as_str(),
            other => panic!("expected text table name, got {other:?}"),
        })
        .collect();
    assert_eq!(
        table_names,
        vec![
            "blocks",
            "components",
            "erc_waivers",
            "nets",
            "pins",
            "review_pins",
            "sourcing",
            "units",
        ]
    );

    let counts = projection
        .query(
            "SELECT \
                (SELECT COUNT(*) FROM blocks), \
                (SELECT COUNT(*) FROM components), \
                (SELECT COUNT(*) FROM units), \
                (SELECT COUNT(*) FROM pins), \
                (SELECT COUNT(*) FROM nets), \
                (SELECT COUNT(*) FROM erc_waivers), \
                (SELECT COUNT(*) FROM review_pins), \
                (SELECT COUNT(*) FROM sourcing)",
        )
        .expect("query counts");
    assert_eq!(counts.row_count, 1);
    assert_eq!(
        counts.rows[0],
        vec![
            QueryValue::Integer(2),
            QueryValue::Integer(2),
            QueryValue::Integer(3),
            QueryValue::Integer(7),
            QueryValue::Integer(3),
            QueryValue::Integer(1),
            QueryValue::Integer(1),
            QueryValue::Integer(2),
        ]
    );
}

fn assert_initial_joins(projection: &CircuitProjection) {
    let smd = projection
        .query(
            "SELECT c.refdes, c.assembly_bucket, s.lcsc, s.vendor \
             FROM components c JOIN sourcing s ON c.id = s.component_id \
             ORDER BY c.refdes",
        )
        .expect("query sourcing join");
    assert_eq!(
        smd.rows,
        vec![
            vec![
                QueryValue::Text("J1".into()),
                QueryValue::Text("manual_tht".into()),
                QueryValue::Null,
                QueryValue::Text("Thonk".into()),
            ],
            vec![
                QueryValue::Text("U1".into()),
                QueryValue::Text("extended_smd".into()),
                QueryValue::Text("C6972".into()),
                QueryValue::Text("LCSC".into()),
            ],
        ]
    );

    let pre_pins = projection
        .query(
            "SELECT refdes, number, state, net FROM pins \
             WHERE net = 'PRE' ORDER BY refdes, number",
        )
        .expect("query PRE net pins");
    assert_eq!(
        pre_pins.rows,
        vec![
            vec![
                QueryValue::Text("J1".into()),
                QueryValue::Text("T".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("PRE".into()),
            ],
            vec![
                QueryValue::Text("U1".into()),
                QueryValue::Text("3".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("PRE".into()),
            ],
        ]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn projection_maintains_parity_across_add_rename_update_and_delete_batch_mutations() {
    let mut circuit = Circuit::new("parity_test");
    let mut symbols = SymbolLibrary::new();
    let mut projection = CircuitProjection::from_circuit(&circuit).expect("init projection");

    // Batch 1: Add initial entities
    let resp1 = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: build_initial_ops(),
        },
        ExecutionMode::Ipc,
    );
    assert!(resp1.ok, "batch 1 failed: {resp1:?}");

    // Batch 2: Rename Block, Component, Net; update sourcing; reassign unit; disconnect pin
    let resp2 = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(1),
            ops: vec![
                BatchOp::RenameBlock {
                    block: "input_preamp".into(),
                    new_name: "front_end".into(),
                },
                BatchOp::UpdateComponent {
                    component: "J1".into(),
                    refdes: Some("J_IN".into()),
                    value: Some("WQP-PJ398SM".into()),
                    footprint: None,
                    assembly_bucket: None,
                    sourcing: Some(Sourcing {
                        vendor: Some("Tayda".into()),
                        vendor_sku: Some("A-2565".into()),
                        ..Sourcing::default()
                    }),
                },
                BatchOp::RenameNet {
                    net: "PRE".into(),
                    new_name: "AUDIO_IN".into(),
                },
                BatchOp::DisconnectPin { pin: "U1.4".into() },
            ],
        },
        ExecutionMode::Ipc,
    );
    assert!(resp2.ok, "batch 2 failed: {resp2:?}");
    assert_eq!(projection.synced_revision(), Some(2));
    assert_post_rename_parity(&projection);

    // Batch 3: Delete Component, Net, and Block
    let resp3 = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(2),
            ops: vec![
                BatchOp::RemoveComponent {
                    component: "J_IN".into(),
                },
                BatchOp::RemoveNet {
                    net: "AUDIO_IN".into(),
                },
                BatchOp::RemoveBlock {
                    block: "front_end".into(),
                },
            ],
        },
        ExecutionMode::Ipc,
    );
    assert!(resp3.ok, "batch 3 failed: {resp3:?}");
    assert_eq!(projection.synced_revision(), Some(3));

    // Verify deleted entities are completely gone and U1.3 is floating
    let q_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Query {
            sql: "SELECT \
                    (SELECT COUNT(*) FROM blocks), \
                    (SELECT COUNT(*) FROM components), \
                    (SELECT COUNT(*) FROM sourcing), \
                    (SELECT COUNT(*) FROM nets), \
                    (SELECT state FROM pins WHERE refdes = 'U1' AND number = '3')"
                .into(),
        },
        ExecutionMode::Ipc,
    );
    assert!(q_resp.ok, "query failed: {q_resp:?}");
    let Some(ResponseData::Query(res)) = q_resp.data else {
        panic!("expected Query response data");
    };
    assert_eq!(
        res.rows[0],
        vec![
            QueryValue::Integer(1),
            QueryValue::Integer(1),
            QueryValue::Integer(1),
            QueryValue::Integer(2),
            QueryValue::Text("floating".into()),
        ]
    );
}

fn assert_post_rename_parity(projection: &CircuitProjection) {
    let units_in_front_end = projection
        .query("SELECT refdes, unit_number FROM units WHERE block = 'front_end' ORDER BY refdes")
        .expect("query renamed block units");
    assert_eq!(
        units_in_front_end.rows,
        vec![
            vec![QueryValue::Text("J_IN".into()), QueryValue::Integer(1)],
            vec![QueryValue::Text("U1".into()), QueryValue::Integer(1)],
        ]
    );

    let renamed_src = projection
        .query("SELECT refdes, vendor, vendor_sku FROM sourcing WHERE refdes = 'J_IN'")
        .expect("query updated sourcing");
    assert_eq!(
        renamed_src.rows,
        vec![vec![
            QueryValue::Text("J_IN".into()),
            QueryValue::Text("Tayda".into()),
            QueryValue::Text("A-2565".into()),
        ]]
    );

    let audio_in_pins = projection
        .query("SELECT refdes, number FROM pins WHERE net = 'AUDIO_IN' ORDER BY refdes")
        .expect("query renamed net pins");
    assert_eq!(
        audio_in_pins.rows,
        vec![
            vec![
                QueryValue::Text("J_IN".into()),
                QueryValue::Text("T".into())
            ],
            vec![QueryValue::Text("U1".into()), QueryValue::Text("3".into())],
        ]
    );

    let u1_pin4 = projection
        .query("SELECT state, net FROM pins WHERE refdes = 'U1' AND number = '4'")
        .expect("query disconnected pin");
    assert_eq!(
        u1_pin4.rows,
        vec![vec![QueryValue::Text("floating".into()), QueryValue::Null]]
    );
}

#[test]
fn projection_rejects_dml_ddl_pragma_and_multi_statement_queries() {
    let mut circuit = Circuit::new("readonly_guard");
    let mut symbols = SymbolLibrary::new();
    let mut projection = CircuitProjection::from_circuit(&circuit).expect("init projection");

    let _ = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: vec![BatchOp::AddBlock {
                name: "power_supply".into(),
                parent_block: None,
                description: None,
            }],
        },
        ExecutionMode::Headless,
    );

    let forbidden = [
        "DELETE FROM blocks",
        "INSERT INTO blocks (id, name) VALUES ('blk_evil', 'evil')",
        "UPDATE blocks SET name = 'hacked'",
        "DROP TABLE blocks",
        "CREATE TABLE evil (x INT)",
        "ALTER TABLE blocks ADD COLUMN extra TEXT",
        "PRAGMA query_only = OFF",
        "ATTACH DATABASE ':memory:' AS extra",
        "SELECT * FROM blocks; DROP TABLE blocks;",
        "/* sneaky */ DELETE FROM blocks",
        "-- comment\nDROP TABLE nets",
        "WITH cte AS (SELECT 1) INSERT INTO blocks (id, name) VALUES ('blk_x', 'x')",
        "BEGIN TRANSACTION",
    ];

    for sql in forbidden {
        let resp = execute_with_projection(
            &mut circuit,
            &mut symbols,
            &mut projection,
            Request::Query { sql: sql.into() },
            ExecutionMode::Headless,
        );
        assert!(
            !resp.ok,
            "expected read-only rejection for SQL `{sql}`, but got ok: {resp:?}"
        );
        let err = resp.error.expect("expected error payload");
        assert_eq!(
            err.code,
            ErrorCode::ReadOnly,
            "expected ReadOnly error code for `{sql}`, got {err:?}"
        );
    }

    // Confirm projection data is completely intact after all rejected attempts
    let still_there = projection
        .query("SELECT name FROM blocks")
        .expect("query blocks after rejections");
    assert_eq!(
        still_there.rows,
        vec![vec![QueryValue::Text("power_supply".into())]]
    );
}

#[test]
fn projection_supports_cte_aggregates_scalar_types_and_reports_syntax_errors() {
    let mut circuit = Circuit::new("types_test");
    let mut symbols = SymbolLibrary::new();
    let mut projection = CircuitProjection::from_circuit(&circuit).expect("init projection");

    let _ = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: build_initial_ops(),
        },
        ExecutionMode::Headless,
    );

    // CTE (WITH ... SELECT) + REAL aggregate + NULL + BLOB
    let cte = projection
        .query(
            "WITH pin_counts AS (SELECT refdes, COUNT(*) AS cnt FROM pins GROUP BY refdes) \
             SELECT AVG(cnt) AS avg_pins, NULL AS empty_col, X'CAFE' AS raw_bytes FROM pin_counts",
        )
        .expect("run CTE query");
    assert_eq!(cte.columns, vec!["avg_pins", "empty_col", "raw_bytes"]);
    assert_eq!(cte.row_count, 1);
    assert_eq!(
        cte.rows[0],
        vec![
            QueryValue::Real(3.5),
            QueryValue::Null,
            QueryValue::Blob(vec![0xCA, 0xFE]),
        ]
    );

    // Empty result set preserves columns and returns row_count = 0
    let empty = projection
        .query("SELECT refdes, value FROM components WHERE assembly_bucket = 'dnp'")
        .expect("run empty query");
    assert_eq!(empty.columns, vec!["refdes", "value"]);
    assert_eq!(empty.row_count, 0);
    assert_eq!(empty.rows.len(), 0);

    // Syntax error returns ErrorCode::Query
    let syntax_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Query {
            sql: "SELECT * FROM nonexistent_table".into(),
        },
        ExecutionMode::Headless,
    );
    assert!(!syntax_resp.ok);
    assert_eq!(syntax_resp.error.expect("error").code, ErrorCode::Query);

    // Failed batch rollback leaves projection unchanged at revision 1
    let bad_batch = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(1),
            ops: vec![
                BatchOp::AddNet {
                    name: "SHOULD_ROLL_BACK".into(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::ConnectPin {
                    pin: "MISSING.1".into(),
                    net: "SHOULD_ROLL_BACK".into(),
                },
            ],
        },
        ExecutionMode::Ipc,
    );
    assert!(!bad_batch.ok);
    assert_eq!(projection.synced_revision(), Some(1));
    let nets = projection
        .query("SELECT name FROM nets WHERE name = 'SHOULD_ROLL_BACK'")
        .expect("verify rollback");
    assert_eq!(nets.row_count, 0);
}

#[test]
fn projection_nets_power_rail_drive_stores_null_internal_and_external() {
    let mut circuit = Circuit::new("power_rail_drive_test");
    circuit
        .nets
        .push(netloom_core::model::Net::new("SIG", None));
    circuit.nets.push(netloom_core::model::Net::power_rail(
        "+5V",
        Some("Power"),
        netloom_core::model::PowerRailDrive::Internal,
    ));
    circuit.nets.push(netloom_core::model::Net::power_rail(
        "+12V",
        Some("Power"),
        netloom_core::model::PowerRailDrive::External,
    ));

    let projection = CircuitProjection::from_circuit(&circuit).expect("init projection");
    let rows = projection
        .query("SELECT name, power_rail_drive FROM nets ORDER BY name")
        .expect("query nets.power_rail_drive")
        .rows;
    assert_eq!(
        rows,
        vec![
            vec![
                QueryValue::Text("+12V".into()),
                QueryValue::Text("external".into()),
            ],
            vec![
                QueryValue::Text("+5V".into()),
                QueryValue::Text("internal".into()),
            ],
            vec![QueryValue::Text("SIG".into()), QueryValue::Null],
        ]
    );
}

#[test]
fn projection_tracks_orphaned_review_pins_across_component_deletion() {
    let mut circuit = Circuit::new("review_pins_test");
    let mut symbols = SymbolLibrary::new();
    let mut projection = CircuitProjection::from_circuit(&circuit).expect("init projection");

    let _ = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: build_initial_ops(),
        },
        ExecutionMode::Ipc,
    );

    let j1_id = circuit
        .components
        .iter()
        .find(|c| c.refdes == "J1")
        .expect("J1")
        .id
        .clone();
    circuit.review_pins.push(ReviewPin {
        id: "rpn_j1_tip".into(),
        target: ReviewTarget::Pin {
            component_id: j1_id.clone(),
            pin_number: "T".into(),
        },
        owner: Some("brett".into()),
        resolved: false,
        orphaned: false,
        messages: vec![ReviewMessage {
            author: "agy".into(),
            body: "Verify tip switch wiring".into(),
        }],
    });
    projection.sync(&circuit).expect("sync review pin");

    let before = projection
        .query("SELECT target_kind, target_id, target_pin_number, orphaned, message_count FROM review_pins WHERE id = 'rpn_j1_tip'")
        .expect("query review pin before delete");
    assert_eq!(
        before.rows[0],
        vec![
            QueryValue::Text("pin".into()),
            QueryValue::Text(j1_id),
            QueryValue::Text("T".into()),
            QueryValue::Integer(0),
            QueryValue::Integer(1),
        ]
    );

    // Removing J1 orphans the Review Pin and updates the projection
    let del_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut projection,
        Request::Batch {
            save: false,
            expected_revision: Some(1),
            ops: vec![BatchOp::RemoveComponent {
                component: "J1".into(),
            }],
        },
        ExecutionMode::Ipc,
    );
    assert!(del_resp.ok);

    let after = projection
        .query("SELECT orphaned FROM review_pins WHERE id = 'rpn_j1_tip'")
        .expect("query review pin after delete");
    assert_eq!(after.rows[0], vec![QueryValue::Integer(1)]);
}
