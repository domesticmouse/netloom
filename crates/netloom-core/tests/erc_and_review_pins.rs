//! Integration tests for ERC protocol (`Request::Check`), ERC Waiver batch operations,
//! Review Pins (`Request::ReviewPin` add/reply/resolve, orphan preservation), YAML round-trip
//! persistence, and `:memory:` SQLite projection synchronization.

use netloom_core::engine::{execute, execute_with_projection};
use netloom_core::erc::ErcRule;
use netloom_core::error::ErrorCode;
use netloom_core::model::{AssemblyBucket, Circuit, PinElectricalType, ReviewTarget, Sourcing};
use netloom_core::persistence::CircuitStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    BatchOp, ExecutionMode, PinSpec, QueryValue, Request, Response, ResponseData, ReviewPinAction,
    ReviewTargetSpec, UnitSpec,
};
use netloom_core::symbol::SymbolLibrary;
use tempfile::TempDir;

fn seed_circuit() -> Circuit {
    let mut circuit = Circuit::new("review_erc_test");
    let resp = execute(
        &mut circuit,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: vec![
                BatchOp::AddBlock {
                    name: "input_preamp".into(),
                    parent_block: None,
                    description: Some("Input stage".into()),
                },
                BatchOp::AddNet {
                    name: "SIG".into(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::AddComponent {
                    refdes: "R1".into(),
                    symbol_id: "Device:R".into(),
                    value: "10k".into(),
                    footprint: Some("Resistor_SMD:R_0603_1608Metric".into()),
                    assembly_bucket: AssemblyBucket::BasicSmd,
                    sourcing: Sourcing {
                        lcsc: Some("C25804".into()),
                        ..Sourcing::default()
                    },
                    units: vec![UnitSpec {
                        unit_number: 1,
                        name: None,
                        block: Some("input_preamp".into()),
                        pins: vec![
                            PinSpec {
                                number: "1".into(),
                                name: "~".into(),
                                electrical_type: PinElectricalType::Passive,
                            },
                            PinSpec {
                                number: "2".into(),
                                name: "~".into(),
                                electrical_type: PinElectricalType::Passive,
                            },
                        ],
                    }],
                },
                BatchOp::ConnectPin {
                    pin: "R1.1".into(),
                    net: "SIG".into(),
                },
            ],
        },
        ExecutionMode::Headless,
    );
    assert!(resp.ok, "seed failed: {resp:?}");
    circuit
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn protocol_check_and_waiver_batch_ops_round_trip_yaml_and_sqlite() {
    let mut circuit = seed_circuit();
    let mut symbols = SymbolLibrary::new();
    let mut proj = CircuitProjection::from_circuit(&circuit).expect("init projection");

    // 1. Check fails because R1.2 is floating.
    let resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Check,
        ExecutionMode::Headless,
    );
    assert!(resp.ok);
    let Some(ResponseData::Check(report)) = resp.data else {
        panic!("expected Check response");
    };
    assert!(!report.passed);
    assert_eq!(report.error_count, 1);
    assert_eq!(report.diagnostics[0].rule, ErcRule::FloatingPin);
    assert_eq!(report.diagnostics[0].target, "R1.2");

    // 2. Reject invalid waiver (unknown rule or blank rationale).
    let rev = circuit.revision;
    let bad_rule = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Batch {
            save: false,
            expected_revision: Some(rev),
            ops: vec![BatchOp::AddErcWaiver {
                rule: "not_a_real_rule".into(),
                target: "R1.2".into(),
                rationale: "because".into(),
                author: Some("brett".into()),
            }],
        },
        ExecutionMode::Headless,
    );
    assert!(!bad_rule.ok);
    assert_eq!(bad_rule.error.unwrap().code, ErrorCode::Validation);

    let rev = circuit.revision;
    let blank_rationale = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Batch {
            save: false,
            expected_revision: Some(rev),
            ops: vec![BatchOp::AddErcWaiver {
                rule: "floating_pin".into(),
                target: "R1.2".into(),
                rationale: "   ".into(),
                author: None,
            }],
        },
        ExecutionMode::Headless,
    );
    assert!(!blank_rationale.ok);
    assert_eq!(blank_rationale.error.unwrap().code, ErrorCode::Validation);

    // 3. Add valid ERC waiver via batch -> revision increments, projection syncs, check passes.
    let rev = circuit.revision;
    let add_wvr = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Batch {
            save: false,
            expected_revision: Some(rev),
            ops: vec![BatchOp::AddErcWaiver {
                rule: "floating_pin".into(),
                target: "R1.2".into(),
                rationale: "Open test pad for scope probe".into(),
                author: Some("brett".into()),
            }],
        },
        ExecutionMode::Headless,
    );
    assert!(add_wvr.ok);
    assert_eq!(circuit.erc_waivers.len(), 1);
    let waiver_id = circuit.erc_waivers[0].id.clone();
    assert!(waiver_id.starts_with("wvr_"));

    let check_waived = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Check,
        ExecutionMode::Headless,
    );
    let Some(ResponseData::Check(report)) = check_waived.data else {
        panic!("expected Check response");
    };
    assert!(report.passed);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.waived_count, 1);

    // 4. Verify SQLite projection has the waiver.
    let q = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Query {
            sql: "SELECT id, rule, target, rationale, author FROM erc_waivers".into(),
        },
        ExecutionMode::Headless,
    );
    let Some(ResponseData::Query(qr)) = q.data else {
        panic!("expected Query response");
    };
    assert_eq!(qr.row_count, 1);
    assert_eq!(qr.rows[0][0], QueryValue::Text(waiver_id.clone()));
    assert_eq!(qr.rows[0][1], QueryValue::Text("floating_pin".into()));
    assert_eq!(qr.rows[0][2], QueryValue::Text("R1.2".into()));

    // 5. Round-trip through <board>.circuit.yaml.
    let dir = TempDir::new().expect("temp dir");
    let store = CircuitStore::new(dir.path().join("main.circuit.yaml"));
    store.save_circuit(&circuit).expect("save circuit");
    let reloaded = store.load_circuit().expect("reload circuit");
    assert_eq!(reloaded.erc_waivers, circuit.erc_waivers);

    // 6. Remove the waiver via batch -> check fails again.
    let rev = circuit.revision;
    let rm = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Batch {
            save: false,
            expected_revision: Some(rev),
            ops: vec![BatchOp::RemoveErcWaiver { waiver: waiver_id }],
        },
        ExecutionMode::Headless,
    );
    assert!(rm.ok);
    assert_eq!(circuit.erc_waivers.len(), 0);

    let check_after_rm = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Check,
        ExecutionMode::Headless,
    );
    let Some(ResponseData::Check(report)) = check_after_rm.data else {
        panic!("expected Check response");
    };
    assert!(!report.passed);
    assert_eq!(report.error_count, 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn review_pins_add_reply_resolve_orphan_preservation_yaml_and_sqlite() {
    let mut circuit = seed_circuit();
    let mut symbols = SymbolLibrary::new();
    let mut proj = CircuitProjection::from_circuit(&circuit).expect("init projection");

    let comp_id = circuit.components[0].id.clone();
    let unit_id = circuit.components[0].units[0].id.clone();
    let block_id = circuit.blocks[0].id.clone();
    let net_id = circuit.nets[0].id.clone();

    // 1. Add Review Pins anchored to Component, Unit, Pin, Block, Net, and Circuit by name.
    let add_comp_pin = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Add {
                target: ReviewTargetSpec::Component {
                    target: "R1".into(),
                },
                author: "brett".into(),
                body: "Check 0603 power rating here".into(),
                owner: Some("agy".into()),
            },
        },
        ExecutionMode::Headless,
    );
    assert!(
        add_comp_pin.ok,
        "add component review pin failed: {add_comp_pin:?}"
    );
    let Some(ResponseData::ReviewPin(rp_comp)) = add_comp_pin.data else {
        panic!("expected ReviewPin response");
    };
    assert!(rp_comp.id.starts_with("rpn_"));
    assert_eq!(
        rp_comp.target,
        ReviewTarget::Component {
            id: comp_id.clone()
        }
    );
    assert!(!rp_comp.resolved);
    assert!(!rp_comp.orphaned);
    assert_eq!(rp_comp.messages.len(), 1);

    let add_unit_pin = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Add {
                target: ReviewTargetSpec::Unit {
                    target: "R1.1".into(),
                },
                author: "agy".into(),
                body: "Unit 1 placement note".into(),
                owner: None,
            },
        },
        ExecutionMode::Headless,
    );
    let Some(ResponseData::ReviewPin(rp_unit)) = add_unit_pin.data else {
        panic!("expected ReviewPin");
    };
    assert_eq!(rp_unit.target, ReviewTarget::Unit { id: unit_id });

    let add_pin_pin = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Add {
                target: ReviewTargetSpec::Pin {
                    target: "R1.1".into(),
                },
                author: "brett".into(),
                body: "Verify pin 1 orientation".into(),
                owner: None,
            },
        },
        ExecutionMode::Headless,
    );
    let Some(ResponseData::ReviewPin(rp_pin)) = add_pin_pin.data else {
        panic!("expected ReviewPin");
    };
    assert_eq!(
        rp_pin.target,
        ReviewTarget::Pin {
            component_id: comp_id,
            pin_number: "1".into(),
        }
    );

    let add_blk_pin = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Add {
                target: ReviewTargetSpec::Block {
                    target: "input_preamp".into(),
                },
                author: "brett".into(),
                body: "Gain staging review".into(),
                owner: None,
            },
        },
        ExecutionMode::Headless,
    );
    let Some(ResponseData::ReviewPin(rp_blk)) = add_blk_pin.data else {
        panic!("expected ReviewPin");
    };
    assert_eq!(rp_blk.target, ReviewTarget::Block { id: block_id });

    let add_net_pin = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Add {
                target: ReviewTargetSpec::Net {
                    target: "SIG".into(),
                },
                author: "agy".into(),
                body: "Keep trace short".into(),
                owner: None,
            },
        },
        ExecutionMode::Headless,
    );
    let Some(ResponseData::ReviewPin(rp_net)) = add_net_pin.data else {
        panic!("expected ReviewPin");
    };
    assert_eq!(rp_net.target, ReviewTarget::Net { id: net_id });

    // 2. Reply and resolve on the component review pin.
    let reply_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Reply {
                id: rp_comp.id.clone(),
                author: "agy".into(),
                body: "Dissipation is <15mW, 0603 (100mW) has >6x margin.".into(),
            },
        },
        ExecutionMode::Headless,
    );
    assert!(reply_resp.ok);
    let Some(ResponseData::ReviewPin(replied)) = reply_resp.data else {
        panic!("expected ReviewPin");
    };
    assert_eq!(replied.messages.len(), 2);

    let resolve_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Resolve {
                id: rp_comp.id.clone(),
                resolved: true,
                author: Some("brett".into()),
                note: Some("Confirmed, closing thread.".into()),
            },
        },
        ExecutionMode::Headless,
    );
    assert!(resolve_resp.ok);
    let Some(ResponseData::ReviewPin(resolved)) = resolve_resp.data else {
        panic!("expected ReviewPin");
    };
    assert!(resolved.resolved);
    assert_eq!(resolved.messages.len(), 3);

    // 3. Delete R1 -> Component, Unit, and Pin review pins survive as orphaned=true;
    //    Block and Net review pins remain orphaned=false.
    let rev = circuit.revision;
    let del_resp = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Batch {
            save: false,
            expected_revision: Some(rev),
            ops: vec![BatchOp::RemoveComponent {
                component: "R1".into(),
            }],
        },
        ExecutionMode::Headless,
    );
    assert!(del_resp.ok);
    assert_eq!(circuit.review_pins.len(), 5);

    // Verify in :memory: SQLite projection.
    let q = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::Query {
            sql: "SELECT target_kind, orphaned, resolved, message_count FROM review_pins ORDER BY target_kind".into(),
        },
        ExecutionMode::Headless,
    );
    let Some(ResponseData::Query(qr)) = q.data else {
        panic!("expected Query");
    };
    assert_eq!(qr.row_count, 5);
    // block: not orphaned; component: orphaned & resolved (3 msgs); net: not orphaned; pin: orphaned; unit: orphaned
    assert_eq!(
        qr.rows[0],
        vec![
            QueryValue::Text("block".into()),
            QueryValue::Integer(0),
            QueryValue::Integer(0),
            QueryValue::Integer(1)
        ]
    );
    assert_eq!(
        qr.rows[1],
        vec![
            QueryValue::Text("component".into()),
            QueryValue::Integer(1),
            QueryValue::Integer(1),
            QueryValue::Integer(3)
        ]
    );
    assert_eq!(
        qr.rows[2],
        vec![
            QueryValue::Text("net".into()),
            QueryValue::Integer(0),
            QueryValue::Integer(0),
            QueryValue::Integer(1)
        ]
    );
    assert_eq!(
        qr.rows[3],
        vec![
            QueryValue::Text("pin".into()),
            QueryValue::Integer(1),
            QueryValue::Integer(0),
            QueryValue::Integer(1)
        ]
    );
    assert_eq!(
        qr.rows[4],
        vec![
            QueryValue::Text("unit".into()),
            QueryValue::Integer(1),
            QueryValue::Integer(0),
            QueryValue::Integer(1)
        ]
    );

    // 4. Orphaned review pins can still be replied to and resolved, and round-trip via YAML.
    let reply_orphan = execute_with_projection(
        &mut circuit,
        &mut symbols,
        &mut proj,
        Request::ReviewPin {
            action: ReviewPinAction::Reply {
                id: rp_pin.id.clone(),
                author: "brett".into(),
                body: "R1 was removed in favor of R10".into(),
            },
        },
        ExecutionMode::Headless,
    );
    assert!(reply_orphan.ok);

    let dir = TempDir::new().expect("temp dir");
    let store = CircuitStore::new(dir.path().join("main.circuit.yaml"));
    store.save_circuit(&circuit).expect("save circuit");
    let reloaded = store.load_circuit().expect("reload circuit");
    assert_eq!(reloaded.review_pins, circuit.review_pins);

    // 5. JSON schemas include check and review_pin.
    let req_json = serde_json::to_string(&schemars::schema_for!(Request)).unwrap();
    let resp_json = serde_json::to_string(&schemars::schema_for!(Response)).unwrap();
    assert!(req_json.contains("review_pin"));
    assert!(req_json.contains("check"));
    assert!(resp_json.contains("waived_count"));
}
