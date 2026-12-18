//! Golden-file and integration tests for KiCad 10 `.net` (version E) and
//! 4-column JLCPCB BOM CSV exporters on the 35-part Envelope Follower U1 benchmark.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use netloom_core::engine::execute_with_symbols;
use netloom_core::error::ErrorCode;
use netloom_core::export::{
    ExportOptions, JLCPCB_BOM_HEADER, export_to_dir, render_jlcpcb_bom_csv, render_kicad_netlist,
};
use netloom_core::model::{
    AssemblyBucket, PinState, Point2D, ReviewPin, ReviewTarget, SheetLayout, UnitPlacement,
};
use netloom_core::persistence::BoardStore;
use netloom_core::protocol::{ExecutionMode, ExportArtifactKind, Request, ResponseData};
use netloom_core::symbol::sexpr::SExpr;

fn u1_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1")
        .canonicalize()
        .expect("u1 fixture directory")
}

fn load_u1_board() -> (
    BoardStore,
    netloom_core::model::Circuit,
    netloom_core::symbol::SymbolLibrary,
) {
    let dir = u1_fixture_dir();
    let store = BoardStore::new(dir.join("envelope_follower_u1.circuit.yaml"));
    let circuit = store.load_circuit().expect("load U1 circuit");
    let symbols = store.load_symbol_library().expect("load U1 symbols");
    (store, circuit, symbols)
}

fn child_list<'a>(node: &'a SExpr, tag: &str) -> Option<&'a [SExpr]> {
    node.as_list()?
        .iter()
        .skip(1)
        .find(|child| child.tag() == Some(tag))?
        .as_list()
}

fn child_scalar<'a>(node: &'a SExpr, tag: &str) -> Option<&'a str> {
    child_list(node, tag)?.get(1)?.as_str()
}

#[test]
fn u1_benchmark_matches_golden_netlist_and_jlcpcb_bom_byte_for_byte() {
    let (_store, circuit, symbols) = load_u1_board();
    let fixture_dir = u1_fixture_dir();

    let golden_net = fs::read_to_string(fixture_dir.join("golden/envelope_follower_u1.net"))
        .expect("golden net");
    let golden_bom =
        fs::read_to_string(fixture_dir.join("golden/envelope_follower_u1_jlcpcb_bom.csv"))
            .expect("golden bom");

    let (rendered_net, net_stats) =
        render_kicad_netlist(&circuit, &symbols, "envelope_follower_u1.circuit.yaml");
    let (rendered_bom, bom_stats) = render_jlcpcb_bom_csv(&circuit);

    assert_eq!(net_stats.component_count, 35);
    assert_eq!(net_stats.net_count, 23);
    assert_eq!(bom_stats.row_count, 10);
    assert_eq!(bom_stats.placement_count, 23);

    assert_eq!(rendered_net, golden_net, "KiCad 10 .net golden mismatch");
    assert_eq!(rendered_bom, golden_bom, "JLCPCB BOM CSV golden mismatch");
}

#[test]
fn u1_netlist_verifies_version_e_structure_dnp_attributes_and_pin_net_fidelity() {
    let (_store, circuit, symbols) = load_u1_board();
    let (netlist, stats) =
        render_kicad_netlist(&circuit, &symbols, "envelope_follower_u1.circuit.yaml");

    let root = SExpr::parse(&netlist).expect("valid S-expression");
    assert_eq!(root.tag(), Some("export"));
    assert_eq!(child_scalar(&root, "version"), Some("E"));

    // Top-level sections required by KiCad 10 version E.
    let design = child_list(&root, "design").expect("design section");
    assert_ne!(design, []);
    let components = child_list(&root, "components").expect("components section");
    let libparts = child_list(&root, "libparts").expect("libparts section");
    let libraries = child_list(&root, "libraries").expect("libraries section");
    let nets = child_list(&root, "nets").expect("nets section");
    assert_eq!(libraries.len(), 1); // `(libraries)`
    assert!(libparts.len() > 1);

    let comp_nodes: Vec<&SExpr> = components.iter().skip(1).collect();
    assert_eq!(comp_nodes.len(), 35);
    assert_eq!(stats.component_count, 35);

    // Check DNP / exclude_from_bom attributes strictly match AssemblyBucket::Dnp.
    let expected_dnp: BTreeSet<&str> = circuit
        .components
        .iter()
        .filter(|c| c.assembly_bucket == AssemblyBucket::Dnp)
        .map(|c| c.refdes.as_str())
        .collect();
    assert_eq!(
        expected_dnp,
        BTreeSet::from(["TP1", "TP2", "TP3", "TP4", "TP5"])
    );

    for comp in &comp_nodes {
        let refdes = child_scalar(comp, "ref").expect("comp ref");
        assert!(!refdes.starts_with('#'), "virtual symbol leaked: {refdes}");

        let has_dnp = comp.as_list().unwrap().iter().any(|child| {
            child.tag() == Some("property") && child_scalar(child, "name") == Some("dnp")
        });
        let has_exclude_bom = comp.as_list().unwrap().iter().any(|child| {
            child.tag() == Some("property")
                && child_scalar(child, "name") == Some("exclude_from_bom")
        });

        if expected_dnp.contains(refdes) {
            assert!(has_dnp, "DNP component {refdes} missing dnp property");
            assert!(
                has_exclude_bom,
                "DNP component {refdes} missing exclude_from_bom property"
            );
        } else {
            assert!(!has_dnp, "non-DNP component {refdes} must not have dnp");
            assert!(
                !has_exclude_bom,
                "non-DNP component {refdes} must not have exclude_from_bom"
            );
        }
    }

    // 100% pin/net fidelity check against the layout-free Circuit model.
    let mut expected_nets: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for comp in &circuit.components {
        for unit in &comp.units {
            for pin in &unit.pins {
                if let PinState::Connected { net } = &pin.state {
                    expected_nets
                        .entry(net.clone())
                        .or_default()
                        .insert((comp.refdes.clone(), pin.number.clone()));
                }
            }
        }
    }

    let mut actual_nets: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for (idx, net_expr) in nets.iter().skip(1).enumerate() {
        assert_eq!(net_expr.tag(), Some("net"));
        assert_eq!(
            child_scalar(net_expr, "code"),
            Some((idx + 1).to_string().as_str())
        );
        let net_name = child_scalar(net_expr, "name").expect("net name").to_owned();
        let entry = actual_nets.entry(net_name).or_default();
        for child in net_expr.as_list().unwrap().iter().skip(1) {
            if child.tag() == Some("node") {
                let r = child_scalar(child, "ref").expect("node ref").to_owned();
                let p = child_scalar(child, "pin").expect("node pin").to_owned();
                assert!(
                    entry.insert((r, p)),
                    "duplicate (ref, pin) node in exported net"
                );
            }
        }
    }

    assert_eq!(actual_nets, expected_nets);
    // Explicitly verify J2.TN (NoConnect) is absent from all nets.
    for pins in actual_nets.values() {
        assert!(
            !pins.contains(&("J2".to_owned(), "TN".to_owned())),
            "NoConnect pin J2.TN must not appear in any signal net"
        );
    }
}

#[test]
fn u1_jlcpcb_bom_groups_smd_and_excludes_tht_and_dnp() {
    let (_store, circuit, _symbols) = load_u1_board();
    let (bom, stats) = render_jlcpcb_bom_csv(&circuit);

    let lines: Vec<&str> = bom.lines().collect();
    assert_eq!(lines[0], JLCPCB_BOM_HEADER);
    assert_eq!(lines.len() - 1, stats.row_count);
    assert_eq!(stats.row_count, 10);
    assert_eq!(stats.placement_count, 23);

    // Verify natural ordering on the 10-resistor 10k 0.1% line.
    assert!(lines.contains(
        &"10k 0.1%,\"R4, R6, R7, R8, R9, R10, R11, R12, R13, R14\",R_0603_1608Metric,C95204"
    ));

    // Parse all designators from column 2 (Designator) across every BOM row.
    let mut emitted_designators = BTreeSet::new();
    for line in lines.iter().skip(1) {
        let rest = line.split_once(',').expect("comment column").1;
        let designators_col = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split_once('"').expect("closing quote").0
        } else {
            rest.split_once(',').expect("footprint column").0
        };
        for refdes in designators_col.split(", ") {
            assert!(
                emitted_designators.insert(refdes.to_owned()),
                "duplicate designator in BOM: {refdes}"
            );
        }
    }
    assert_eq!(emitted_designators.len(), 23);

    // Strictly exclude all 7 Manual THT parts and all 5 DNP test points (even though TP1..TP5 have LCSC C5199801).
    for excluded in [
        "J_PWR", "C1", "C2", "J1", "RV1", "C7", "J2", "TP1", "TP2", "TP3", "TP4", "TP5",
    ] {
        assert!(
            !emitted_designators.contains(excluded),
            "BOM must exclude Manual THT / DNP designator '{excluded}'"
        );
    }
    assert!(
        !bom.contains("C5199801"),
        "BOM must exclude DNP LCSC part number C5199801"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn review_pins_and_layout_mutations_produce_byte_identical_exports() {
    let fixture_dir = u1_fixture_dir();
    let work = tempfile::tempdir().expect("tempdir");
    let board_path = work.path().join("envelope_follower_u1.circuit.yaml");
    fs::copy(
        fixture_dir.join("envelope_follower_u1.circuit.yaml"),
        &board_path,
    )
    .expect("copy circuit");
    fs::copy(
        fixture_dir.join("envelope_follower_u1.symbols.kicad_sym"),
        work.path().join("envelope_follower_u1.symbols.kicad_sym"),
    )
    .expect("copy symbols");

    let store = BoardStore::new(&board_path);

    // 1. Baseline export with NO layout.yaml on disk.
    let out_baseline = work.path().join("out_baseline");
    let circuit_base = store.load_circuit().unwrap();
    let symbols_base = store.load_symbol_library().unwrap();
    let base_res = export_to_dir(
        &circuit_base,
        &symbols_base,
        &store.paths().board_name(),
        &out_baseline,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(base_res.artifacts.len(), 2);
    let base_net = fs::read(out_baseline.join("envelope_follower_u1.net")).unwrap();
    let base_bom = fs::read(out_baseline.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap();

    // 2. Write a populated <board>.layout.yaml with custom coordinates & rotations.
    let mut layout = SheetLayout::default();
    for (idx, comp) in circuit_base.components.iter().enumerate() {
        for unit in &comp.units {
            layout.units.insert(
                unit.id.clone(),
                UnitPlacement {
                    x: f64::from(u32::try_from(idx).unwrap()) * 12.7,
                    y: 25.4,
                    rotation_deg: 90,
                    mirror_x: false,
                    mirror_y: false,
                },
            );
        }
    }
    layout
        .review_pin_anchors
        .insert("rpn_test".to_owned(), Point2D { x: 10.0, y: 20.0 });
    store.save_layout(&layout).unwrap();
    assert!(store.paths().layout_yaml.exists());

    // 3. Export after creating layout.yaml -> byte-identical!
    let out_with_layout = work.path().join("out_with_layout");
    let circuit_after_layout = store.load_circuit().unwrap();
    export_to_dir(
        &circuit_after_layout,
        &symbols_base,
        &store.paths().board_name(),
        &out_with_layout,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(out_with_layout.join("envelope_follower_u1.net")).unwrap(),
        base_net
    );
    assert_eq!(
        fs::read(out_with_layout.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        base_bom
    );

    // 4. Mutate layout.yaml heavily and delete it -> still byte-identical!
    for placement in layout.units.values_mut() {
        placement.x += 999.0;
        placement.rotation_deg = 270;
    }
    store.save_layout(&layout).unwrap();
    fs::remove_file(&store.paths().layout_yaml).unwrap();
    assert!(!store.paths().layout_yaml.exists());

    let out_deleted_layout = work.path().join("out_deleted_layout");
    let circuit_after_delete = store.load_circuit().unwrap();
    export_to_dir(
        &circuit_after_delete,
        &symbols_base,
        &store.paths().board_name(),
        &out_deleted_layout,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(out_deleted_layout.join("envelope_follower_u1.net")).unwrap(),
        base_net
    );
    assert_eq!(
        fs::read(out_deleted_layout.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        base_bom
    );

    // 5. Add Review Pins to the Circuit -> strictly excluded, outputs remain byte-identical!
    let mut circuit_with_pins = circuit_base;
    let u1_id = circuit_with_pins
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .unwrap()
        .id
        .clone();
    circuit_with_pins.review_pins.push(ReviewPin::new(
        ReviewTarget::Circuit,
        "human",
        "DO_NOT_LEAK_CIRCUIT_PIN",
        Some("agy"),
    ));
    circuit_with_pins.review_pins.push(ReviewPin::new(
        ReviewTarget::Component { id: u1_id },
        "agy",
        "DO_NOT_LEAK_COMPONENT_PIN",
        None,
    ));

    let out_with_pins = work.path().join("out_with_pins");
    export_to_dir(
        &circuit_with_pins,
        &symbols_base,
        &store.paths().board_name(),
        &out_with_pins,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(out_with_pins.join("envelope_follower_u1.net")).unwrap(),
        base_net
    );
    assert_eq!(
        fs::read(out_with_pins.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        base_bom
    );
}

#[test]
fn engine_executes_request_export_and_rejects_sch_cleanly() {
    let (_store, mut circuit, mut symbols) = load_u1_board();
    let dir = tempfile::tempdir().unwrap();

    let ok_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::Export {
            net: true,
            sch: false,
            bom: true,
            out_dir: Some(dir.path().to_string_lossy().into_owned()),
        },
        ExecutionMode::Headless,
    );
    assert!(ok_resp.ok);
    match ok_resp.data {
        Some(ResponseData::Export(res)) => {
            assert_eq!(res.out_dir, dir.path().to_string_lossy());
            assert_eq!(res.artifacts.len(), 2);
            assert_eq!(res.artifacts[0].kind, ExportArtifactKind::Netlist);
            assert_eq!(res.artifacts[1].kind, ExportArtifactKind::JlcpcbBom);
            assert!(Path::new(&res.artifacts[0].path).starts_with(dir.path()));
            assert!(Path::new(&res.artifacts[1].path).starts_with(dir.path()));
            assert!(Path::new(&res.artifacts[0].path).exists());
            assert!(Path::new(&res.artifacts[1].path).exists());
        }
        other => panic!("expected Export response, got {other:?}"),
    }

    let sch_dir = tempfile::tempdir().unwrap();
    let sch_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::Export {
            net: false,
            sch: true,
            bom: false,
            out_dir: Some(sch_dir.path().to_string_lossy().into_owned()),
        },
        ExecutionMode::Headless,
    );
    assert!(!sch_resp.ok);
    let err = sch_resp.error.expect("error payload");
    assert_eq!(err.code, ErrorCode::Validation);
    assert!(err.message.contains("#16"));
}
