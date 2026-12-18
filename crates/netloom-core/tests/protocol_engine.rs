//! Integration tests for the typed Request/Response protocol, dual UUID-or-name addressing,
//! optimistic concurrency (CONFLICT), atomic batch rollback, and describe progressive discovery.

use netloom_core::engine::execute;
use netloom_core::error::ErrorCode;
use netloom_core::model::{
    AssemblyBucket, Circuit, PinElectricalType, PinState, PowerRail, Sourcing,
};
use netloom_core::protocol::{
    BatchOp, ExecutionMode, PinSpec, Request, Response, ResponseData, UnitSpec,
};

fn tl074_add_op() -> BatchOp {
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

#[test]
fn request_and_response_generate_valid_json_schemas() {
    let req_schema = schemars::schema_for!(Request);
    let resp_schema = schemars::schema_for!(Response);

    let req_json = serde_json::to_string(&req_schema).expect("serialize request schema");
    let resp_json = serde_json::to_string(&resp_schema).expect("serialize response schema");

    assert!(req_json.contains("expected_revision"));
    assert!(resp_json.contains("revision"));
    assert!(resp_json.contains("dirty"));
    assert!(resp_json.contains("parts_search"));
    assert!(resp_json.contains("parts_datasheet"));
}

#[test]
fn parts_protocol_payloads_and_error_codes_round_trip() {
    use netloom_core::protocol::{
        ErrorPayload, PartCatalogMatch, PartsDatasheetResult, PartsLibraryClass, PartsSearchResult,
        ResponseMeta,
    };

    assert_eq!(
        PartsLibraryClass::Basic.assembly_bucket(),
        AssemblyBucket::BasicSmd
    );
    assert_eq!(
        PartsLibraryClass::PreferredExtended.assembly_bucket(),
        AssemblyBucket::ExtendedSmd
    );
    assert_eq!(
        PartsLibraryClass::Extended.assembly_bucket(),
        AssemblyBucket::ExtendedSmd
    );

    let search = PartsSearchResult {
        query: "TL074".into(),
        provider: "jlcpcb".into(),
        basic_only: false,
        limit: 8,
        matches: vec![PartCatalogMatch {
            lcsc: "C6972".into(),
            mpn: Some("TL074CDR".into()),
            manufacturer: Some("Texas Instruments".into()),
            package: Some("SOIC-14".into()),
            library_class: PartsLibraryClass::Extended,
            assembly_bucket: AssemblyBucket::ExtendedSmd,
            stock: 12_345,
            unit_price_usd: Some(0.3125),
            datasheet_url: Some("https://datasheet.lcsc.com/C6972.pdf".into()),
            product_url: Some("https://www.lcsc.com/product-detail/C6972.html".into()),
            description: Some("Quad JFET op-amp".into()),
        }],
    };
    let meta = ResponseMeta {
        mode: ExecutionMode::Headless,
        revision: 0,
        dirty: false,
    };
    let resp = Response::success(meta, ResponseData::PartsSearch(search.clone()));
    let encoded = serde_json::to_string(&resp).expect("serialize search response");
    let decoded: Response = serde_json::from_str(&encoded).expect("deserialize search response");
    assert_eq!(decoded.data, Some(ResponseData::PartsSearch(search)));

    let ds = PartsDatasheetResult {
        lcsc: "C6972".into(),
        datasheet_path: "datasheets/C6972.pdf".into(),
        datasheet_url: Some("https://datasheet.lcsc.com/C6972.pdf".into()),
        cached: false,
    };
    let ds_resp = Response::success(meta, ResponseData::PartsDatasheet(ds.clone()));
    let ds_encoded = serde_json::to_string(&ds_resp).expect("serialize datasheet response");
    let ds_decoded: Response =
        serde_json::from_str(&ds_encoded).expect("deserialize datasheet response");
    assert_eq!(ds_decoded.data, Some(ResponseData::PartsDatasheet(ds)));

    let err_resp = Response::failure_payload(
        meta,
        ErrorPayload {
            code: ErrorCode::RateLimited,
            message: "HTTP 429 from jlcpcb".into(),
            expected_revision: None,
            actual_revision: None,
        },
    );
    assert!(!err_resp.ok);
    assert_eq!(
        err_resp.error.as_ref().unwrap().code,
        ErrorCode::RateLimited
    );
    assert_ne!(ErrorCode::Network, ErrorCode::RateLimited);
}

#[test]
fn batch_builds_multi_unit_circuit_and_supports_dual_uuid_or_name_addressing() {
    let mut circuit = Circuit::new("envelope_follower");

    // Batch 1: create blocks, multi-unit component, nets, and wire pins by name
    let resp = execute(
        &mut circuit,
        Request::Batch {
            expected_revision: Some(0),
            ops: vec![
                BatchOp::AddBlock {
                    name: "power_supply".into(),
                    parent_block: None,
                    description: Some("Dual +/-12V rail".into()),
                },
                BatchOp::AddBlock {
                    name: "input_preamp".into(),
                    parent_block: None,
                    description: Some("Input stage".into()),
                },
                tl074_add_op(),
                BatchOp::AddNet {
                    name: "PRE".into(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::AddNet {
                    name: "+12V".into(),
                    net_class: Some("Power".into()),
                    power_rail: Some(PowerRail {
                        externally_driven: true,
                    }),
                },
                BatchOp::ConnectPin {
                    pin: "U1.3".into(),
                    net: "PRE".into(),
                },
                BatchOp::SetPinNoConnect { pin: "U1.2".into() },
            ],
        },
        ExecutionMode::Headless,
    );

    assert!(resp.ok, "expected ok response, got: {resp:?}");
    assert_eq!(resp.meta.mode, ExecutionMode::Headless);
    assert_eq!(resp.meta.revision, 1);
    assert!(!resp.meta.dirty);

    let u1_id = circuit.components[0].id.clone();
    let unit1_id = circuit.components[0].units[0].id.clone();
    let power_block_id = circuit.blocks[0].id.clone();
    let rail_net_id = circuit.nets[1].id.clone();

    // Batch 2: address component, unit, pin, net, and block by UUID
    let resp2 = execute(
        &mut circuit,
        Request::Batch {
            expected_revision: Some(1),
            ops: vec![
                BatchOp::ConnectPin {
                    pin: format!("{u1_id}.4"),
                    net: rail_net_id,
                },
                BatchOp::AssignUnitBlock {
                    unit: unit1_id,
                    block: Some(power_block_id),
                },
            ],
        },
        ExecutionMode::Ipc,
    );

    assert!(resp2.ok, "expected ok response, got: {resp2:?}");
    assert_eq!(resp2.meta.mode, ExecutionMode::Ipc);
    assert_eq!(resp2.meta.revision, 2);
    assert!(resp2.meta.dirty);
    assert_eq!(
        circuit.components[0].units[0].block.as_deref(),
        Some("power_supply")
    );
    assert_eq!(
        circuit.components[0].units[0].pins[0].state,
        PinState::Connected { net: "PRE".into() }
    );
    assert_eq!(
        circuit.components[0].units[0].pins[1].state,
        PinState::NoConnect
    );
    assert_eq!(
        circuit.components[0].units[1].pins[0].state,
        PinState::Connected { net: "+12V".into() }
    );
}

#[test]
fn stale_expected_revision_returns_conflict_without_mutating() {
    let mut circuit = Circuit::new("demo");
    circuit.revision = 4;

    let resp = execute(
        &mut circuit,
        Request::Batch {
            expected_revision: Some(3),
            ops: vec![BatchOp::AddNet {
                name: "SHOULD_NOT_EXIST".into(),
                net_class: None,
                power_rail: None,
            }],
        },
        ExecutionMode::Headless,
    );

    assert!(!resp.ok);
    let err = resp.error.expect("expected error payload");
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(resp.meta.revision, 4);
    assert_eq!(circuit.nets.len(), 0);
}

#[test]
fn failed_op_rolls_back_entire_batch_atomically() {
    let mut circuit = Circuit::new("demo");

    let resp = execute(
        &mut circuit,
        Request::Batch {
            expected_revision: Some(0),
            ops: vec![
                BatchOp::AddNet {
                    name: "TEMP_NET".into(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::ConnectPin {
                    pin: "MISSING.1".into(),
                    net: "TEMP_NET".into(),
                },
            ],
        },
        ExecutionMode::Headless,
    );

    assert!(!resp.ok);
    assert_eq!(resp.error.expect("error").code, ErrorCode::NotFound);
    assert_eq!(circuit.revision, 0);
    assert_eq!(circuit.nets.len(), 0);
}

#[test]
fn describe_filters_by_search_term_across_blocks_components_sourcing_and_nets() {
    let mut circuit = Circuit::new("envelope_follower");
    let _ = execute(
        &mut circuit,
        Request::Batch {
            expected_revision: Some(0),
            ops: vec![
                BatchOp::AddBlock {
                    name: "power_supply".into(),
                    parent_block: None,
                    description: None,
                },
                BatchOp::AddBlock {
                    name: "input_preamp".into(),
                    parent_block: None,
                    description: None,
                },
                tl074_add_op(),
                BatchOp::AddNet {
                    name: "PRE".into(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::ConnectPin {
                    pin: "U1.3".into(),
                    net: "PRE".into(),
                },
            ],
        },
        ExecutionMode::Headless,
    );

    // Search by LCSC part number (case-insensitive)
    let resp = execute(
        &mut circuit,
        Request::Describe {
            search: Some("c6972".into()),
        },
        ExecutionMode::Headless,
    );

    assert!(resp.ok);
    let Some(ResponseData::Describe(desc)) = resp.data else {
        panic!("expected Describe response data");
    };
    assert_eq!(desc.components.len(), 1);
    assert_eq!(desc.components[0].refdes, "U1");
    assert_eq!(desc.nets.len(), 0);
}
