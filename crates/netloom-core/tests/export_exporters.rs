//! Golden-file and integration tests for KiCad 10 `.net` (version E) and
//! 4-column JLCPCB BOM CSV exporters on the 35-part Envelope Follower U1 benchmark.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use netloom_core::engine::execute_with_symbols;
use netloom_core::export::{
    ExportOptions, JLCPCB_BOM_HEADER, KICAD_SCH_VERSION, export_to_dir, render_jlcpcb_bom_csv,
    render_kicad_netlist, render_kicad_schematic,
};
use netloom_core::model::{
    AssemblyBucket, PinState, Point2D, ReviewPin, ReviewTarget, SheetLayout, UnitPlacement,
};
use netloom_core::persistence::CircuitStore;
use netloom_core::protocol::{ExecutionMode, ExportArtifactKind, Request, ResponseData};
use netloom_core::symbol::sexpr::SExpr;

fn u1_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1")
        .canonicalize()
        .expect("u1 fixture directory")
}

fn load_u1_board() -> (
    CircuitStore,
    netloom_core::model::Circuit,
    netloom_core::symbol::SymbolLibrary,
) {
    let dir = u1_fixture_dir();
    let store = CircuitStore::new(dir.join("envelope_follower_u1.circuit.yaml"));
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
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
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

    let store = CircuitStore::new(&board_path);

    // 1. Baseline export with NO layout.yaml on disk.
    let out_baseline = work.path().join("out_baseline");
    let circuit_base = store.load_circuit().unwrap();
    let symbols_base = store.load_symbol_library().unwrap();
    let base_res = export_to_dir(
        &circuit_base,
        &symbols_base,
        None,
        &store.paths().circuit_name(),
        &out_baseline,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(base_res.artifacts.len(), 3);
    let base_net = fs::read(out_baseline.join("envelope_follower_u1.net")).unwrap();
    let base_sch = fs::read(out_baseline.join("envelope_follower_u1.kicad_sch")).unwrap();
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

    // 3. Export after creating layout.yaml -> .net and BOM are byte-identical!
    let out_with_layout = work.path().join("out_with_layout");
    let circuit_after_layout = store.load_circuit().unwrap();
    export_to_dir(
        &circuit_after_layout,
        &symbols_base,
        Some(&layout),
        &store.paths().circuit_name(),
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
        None,
        &store.paths().circuit_name(),
        &out_deleted_layout,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(out_deleted_layout.join("envelope_follower_u1.net")).unwrap(),
        base_net
    );
    assert_eq!(
        fs::read(out_deleted_layout.join("envelope_follower_u1.kicad_sch")).unwrap(),
        base_sch
    );
    assert_eq!(
        fs::read(out_deleted_layout.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        base_bom
    );

    // 5. Add Review Pins to the Circuit -> strictly excluded, all 3 outputs remain byte-identical!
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
        None,
        &store.paths().circuit_name(),
        &out_with_pins,
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(out_with_pins.join("envelope_follower_u1.net")).unwrap(),
        base_net
    );
    assert_eq!(
        fs::read(out_with_pins.join("envelope_follower_u1.kicad_sch")).unwrap(),
        base_sch
    );
    assert_eq!(
        fs::read(out_with_pins.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        base_bom
    );
}

#[test]
fn engine_executes_request_export_including_sch() {
    let (_store, mut circuit, mut symbols) = load_u1_board();
    let dir = tempfile::tempdir().unwrap();

    let ok_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::Export {
            net: true,
            sch: true,
            bom: true,
            out_dir: Some(dir.path().to_string_lossy().into_owned()),
        },
        ExecutionMode::Headless,
    );
    assert!(ok_resp.ok);
    match ok_resp.data {
        Some(ResponseData::Export(res)) => {
            assert_eq!(res.out_dir, dir.path().to_string_lossy());
            assert_eq!(res.artifacts.len(), 3);
            assert_eq!(res.artifacts[0].kind, ExportArtifactKind::Netlist);
            assert_eq!(res.artifacts[1].kind, ExportArtifactKind::Schematic);
            assert_eq!(res.artifacts[2].kind, ExportArtifactKind::JlcpcbBom);
            assert_eq!(res.schematic_units, Some(39));
            assert_eq!(res.schematic_pwr_flags, Some(3));
            assert_eq!(res.schematic_no_connects, Some(1));
            for artifact in &res.artifacts {
                assert!(Path::new(&artifact.path).starts_with(dir.path()));
                assert!(Path::new(&artifact.path).exists());
            }
        }
        other => panic!("expected Export response, got {other:?}"),
    }
}

fn find_kicad_cli() -> Option<PathBuf> {
    let macos_default = PathBuf::from("/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli");
    if macos_default.exists() {
        return Some(macos_default);
    }
    let output = Command::new("which").arg("kicad-cli").output().ok()?;
    if output.status.success() {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    None
}

type CompParityMap = BTreeMap<String, (String, String, bool, bool)>;
type NetParitySet = BTreeSet<BTreeSet<(String, String)>>;

fn parse_netlist_for_parity(net_text: &str) -> (CompParityMap, NetParitySet) {
    let root = SExpr::parse(net_text).expect("valid .net S-expression");
    let mut comps = CompParityMap::new();
    if let Some(components) = child_list(&root, "components") {
        for comp in components.iter().skip(1) {
            if comp.tag() != Some("comp") {
                continue;
            }
            let Some(refdes) = child_scalar(comp, "ref") else {
                continue;
            };
            if refdes.starts_with('#') {
                continue;
            }
            let value = child_scalar(comp, "value").unwrap_or("").to_owned();
            let footprint = child_scalar(comp, "footprint").unwrap_or("").to_owned();
            let items = comp.as_list().unwrap();
            let has_dnp = items.iter().any(|c| {
                c.tag() == Some("dnp")
                    || (c.tag() == Some("property") && child_scalar(c, "name") == Some("dnp"))
            });
            let has_exclude_bom = items.iter().any(|c| {
                c.tag() == Some("exclude_from_bom")
                    || (c.tag() == Some("property")
                        && child_scalar(c, "name") == Some("exclude_from_bom"))
            });
            comps.insert(
                refdes.to_owned(),
                (value, footprint, has_dnp, has_exclude_bom),
            );
        }
    }

    let mut nets = NetParitySet::new();
    if let Some(nets_list) = child_list(&root, "nets") {
        for net in nets_list.iter().skip(1) {
            if net.tag() != Some("net") {
                continue;
            }
            let net_name = child_scalar(net, "name").unwrap_or("");
            let stripped = net_name.trim_start_matches('/');
            if stripped.is_empty()
                || stripped == "NC"
                || stripped == "~"
                || stripped.starts_with("unconnected-")
                || stripped.starts_with("unconnected_")
            {
                continue;
            }
            let mut pins = BTreeSet::new();
            for child in net.as_list().unwrap().iter().skip(1) {
                if child.tag() == Some("node") {
                    let Some(r) = child_scalar(child, "ref") else {
                        continue;
                    };
                    if r.starts_with('#') {
                        continue;
                    }
                    let Some(p) = child_scalar(child, "pin") else {
                        continue;
                    };
                    pins.insert((r.to_owned(), p.to_owned()));
                }
            }
            if !pins.is_empty() {
                nets.insert(pins);
            }
        }
    }

    (comps, nets)
}

fn verify_with_kicad_cli(sch_path: &Path, direct_net_text: &str) {
    let Some(kicad_cli) = find_kicad_cli() else {
        return;
    };

    let tmp = tempfile::tempdir().expect("kicad-cli tempdir");
    let erc_json = tmp.path().join("erc.json");
    let sch_net_path = tmp.path().join("from_sch.net");

    let erc_out = Command::new(&kicad_cli)
        .args([
            "sch",
            "erc",
            "--severity-all",
            "--format",
            "json",
            "-o",
            erc_json.to_str().unwrap(),
            sch_path.to_str().unwrap(),
        ])
        .output()
        .expect("run kicad-cli sch erc");
    assert!(
        erc_out.status.success(),
        "kicad-cli sch erc failed (rc={:?}): {}",
        erc_out.status.code(),
        String::from_utf8_lossy(&erc_out.stderr)
    );

    let erc_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&erc_json).expect("read erc.json"))
            .expect("parse erc.json");
    let mut errors = Vec::new();
    let mut non_lib_warnings = Vec::new();
    if let Some(sheets) = erc_val["sheets"].as_array() {
        for sheet in sheets {
            if let Some(violations) = sheet["violations"].as_array() {
                for v in violations {
                    let sev = v["severity"].as_str().unwrap_or("");
                    let vtype = v["type"].as_str().unwrap_or("");
                    let desc = v["description"].as_str().unwrap_or("");
                    if sev == "error" {
                        errors.push(format!("{vtype}: {desc}"));
                    } else if vtype == "lib_symbol_mismatch" {
                        // U1 uses synthetic fixture symbols for circuit components, which may
                        // differ from a host KiCad 10 library; PWR_FLAG must never mismatch.
                        if desc.contains("PWR_FLAG") {
                            non_lib_warnings.push(format!("{vtype}: {desc}"));
                        }
                    } else if !matches!(vtype, "lib_symbol_issues" | "footprint_link_issues") {
                        non_lib_warnings.push(format!("{vtype}: {desc}"));
                    }
                }
            }
        }
    }
    assert!(
        errors.is_empty(),
        "kicad-cli sch erc reported {} error(s): {errors:#?}",
        errors.len()
    );
    assert!(
        non_lib_warnings.is_empty(),
        "kicad-cli sch erc reported {} electrical warning(s): {non_lib_warnings:#?}",
        non_lib_warnings.len()
    );

    let net_out = Command::new(&kicad_cli)
        .args([
            "sch",
            "export",
            "netlist",
            "--format",
            "kicadsexpr",
            "-o",
            sch_net_path.to_str().unwrap(),
            sch_path.to_str().unwrap(),
        ])
        .output()
        .expect("run kicad-cli sch export netlist");
    assert!(
        net_out.status.success(),
        "kicad-cli sch export netlist failed: {}",
        String::from_utf8_lossy(&net_out.stderr)
    );

    let sch_net_text = fs::read_to_string(&sch_net_path).expect("read exported sch netlist");
    let (exp_comps, exp_nets) = parse_netlist_for_parity(direct_net_text);
    let (got_comps, got_nets) = parse_netlist_for_parity(&sch_net_text);

    assert_eq!(got_comps, exp_comps, "component & DNP parity mismatch");
    assert_eq!(got_nets, exp_nets, "netlist connectivity parity mismatch");
}

#[test]
fn u1_schematic_structure_layout_fallback_pwr_flags_and_kicad_cli_parity() {
    let (_store, circuit, symbols) = load_u1_board();
    let (direct_net, _) =
        render_kicad_netlist(&circuit, &symbols, "envelope_follower_u1.circuit.yaml");

    // 1. Auto-layout fallback (no SheetLayout).
    let (sch_auto, stats_auto) =
        render_kicad_schematic(&circuit, &symbols, None, "envelope_follower_u1");
    assert_eq!(stats_auto.unit_count, 39);
    assert_eq!(stats_auto.layout_placed_units, 0);
    assert_eq!(stats_auto.auto_placed_units, 39);
    assert_eq!(stats_auto.pwr_flag_count, 3); // +12V, -12V, GND
    assert_eq!(stats_auto.no_connect_count, 1); // J2.TN

    // Verify valid S-expression, KiCad 10 version, flattened lib_symbols (no extends), no justify center.
    let root = SExpr::parse(&sch_auto).expect("valid .kicad_sch S-expression");
    assert_eq!(root.tag(), Some("kicad_sch"));
    assert_eq!(
        child_scalar(&root, "version"),
        Some(KICAD_SCH_VERSION.to_string().as_str())
    );
    assert!(!sch_auto.contains("(extends "));
    assert!(!sch_auto.contains("(justify center)"));
    assert!(sch_auto.contains("\"Amplifier_Operational:TL074\""));
    assert!(sch_auto.contains("\"TL074_1_1\""));
    assert!(sch_auto.contains("\"TL074_5_1\""));
    assert!(sch_auto.contains("\"power:PWR_FLAG\""));
    assert!(sch_auto.contains("#FLG01"));
    assert!(sch_auto.contains("#FLG02"));
    assert!(sch_auto.contains("#FLG03"));

    // Verify PWR_FLAG isolation: zero PWR_FLAG / #FLG occurrences in direct .net and BOM CSV.
    assert!(!direct_net.contains("PWR_FLAG"));
    assert!(!direct_net.contains("#FLG"));
    let (bom_csv, _) = render_jlcpcb_bom_csv(&circuit);
    assert!(!bom_csv.contains("PWR_FLAG"));
    assert!(!bom_csv.contains("#FLG"));

    // 2. Partial + full custom SheetLayout with rotations and mirrors.
    let mut partial_layout = SheetLayout::default();
    let mut full_layout = SheetLayout::default();
    let mut unit_idx = 0usize;
    for comp in &circuit.components {
        for unit in &comp.units {
            let col = unit_idx % 6;
            let row = unit_idx / 6;
            #[expect(
                clippy::cast_precision_loss,
                reason = "coordinate/index values fit well within f64/f32 mantissa precision"
            )]
            let pl = UnitPlacement {
                x: 38.1 + (col as f64) * 50.8,
                y: 38.1 + (row as f64) * 40.64,
                rotation_deg: match unit_idx % 4 {
                    1 => 90,
                    2 => 180,
                    3 => 270,
                    _ => 0,
                },
                mirror_x: unit_idx.is_multiple_of(7),
                mirror_y: unit_idx.is_multiple_of(11),
            };
            if unit_idx < 10 {
                partial_layout.units.insert(unit.id.clone(), pl);
            }
            full_layout.units.insert(unit.id.clone(), pl);
            unit_idx += 1;
        }
    }

    let (sch_partial, stats_partial) = render_kicad_schematic(
        &circuit,
        &symbols,
        Some(&partial_layout),
        "envelope_follower_u1",
    );
    assert_eq!(stats_partial.unit_count, 39);
    assert_eq!(stats_partial.layout_placed_units, 10);
    assert_eq!(stats_partial.auto_placed_units, 29);
    assert!(SExpr::parse(&sch_partial).is_ok());

    let (sch_full, stats_full) = render_kicad_schematic(
        &circuit,
        &symbols,
        Some(&full_layout),
        "envelope_follower_u1",
    );
    assert_eq!(stats_full.unit_count, 39);
    assert_eq!(stats_full.layout_placed_units, 39);
    assert_eq!(stats_full.auto_placed_units, 0);
    assert!(SExpr::parse(&sch_full).is_ok());
    assert_ne!(sch_auto, sch_full);

    // 3. Hard verification gate via kicad-cli (when available): 0 ERC errors + 100% netlist & DNP parity
    //    for BOTH auto-layout (without .layout.yaml) and custom SheetLayout (with .layout.yaml).
    let work = tempfile::tempdir().expect("tempdir");
    let sch_auto_path = work.path().join("u1_auto.kicad_sch");
    let sch_full_path = work.path().join("u1_layout.kicad_sch");
    fs::write(&sch_auto_path, &sch_auto).unwrap();
    fs::write(&sch_full_path, &sch_full).unwrap();

    verify_with_kicad_cli(&sch_auto_path, &direct_net);
    verify_with_kicad_cli(&sch_full_path, &direct_net);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step test covering lockfile, fallback, deduplication, and export isolation"
)]
fn schematic_pwr_flag_uses_lockfile_first_falls_back_cleanly_guards_duplicates_and_isolates_exports()
 {
    use netloom_core::model::{
        AssemblyBucket, Circuit, Component, Net, Pin, PinElectricalType, PinState, Sourcing, Unit,
    };
    use netloom_core::symbol::{PWR_FLAG_SYMBOL_ID, SymbolLibrary};

    let mut circuit = Circuit::new("pwr_flag_modes");
    circuit.nets.push(Net::power_rail(
        "GND",
        Some("Power"),
        netloom_core::model::PowerRailDrive::External,
    ));
    let mut p1 = Pin::new("1", "1", PinElectricalType::Passive);
    p1.state = PinState::Connected {
        net: "GND".to_owned(),
    };
    circuit.components.push(Component::new(
        "R1",
        "Device:R",
        "10k",
        Some("Resistor_SMD:R_0603_1608Metric"),
        AssemblyBucket::BasicSmd,
        Sourcing {
            lcsc: Some("C25804".to_owned()),
            ..Sourcing::default()
        },
        vec![Unit::new(1, None, None, vec![p1])],
    ));

    // 1. Offline built-in fallback when power:PWR_FLAG is absent from SymbolLibrary.
    let empty_symbols = SymbolLibrary::new();
    let (sch_fallback, stats_fallback) =
        render_kicad_schematic(&circuit, &empty_symbols, None, "pwr_flag_modes");
    assert_eq!(stats_fallback.pwr_flag_count, 1);
    assert!(SExpr::parse(&sch_fallback).is_ok());
    assert!(sch_fallback.contains("(symbol \"power:PWR_FLAG\""));
    assert!(sch_fallback.contains("(power global)"));
    assert!(sch_fallback.contains("(property \"ki_keywords\" \"flag power\""));
    assert!(sch_fallback.contains("(symbol \"PWR_FLAG_0_0\""));
    assert!(sch_fallback.contains("(symbol \"PWR_FLAG_0_1\""));
    assert!(!sch_fallback.contains("PWR_FLAG_1_1"));

    // 2. Lockfile-first embedding when power:PWR_FLAG is present in SymbolLibrary.
    let custom_pwr_flag = r##"(kicad_symbol_lib
        (version 20241209)
        (generator "kicad_symbol_editor")
        (symbol "PWR_FLAG"
            (power global)
            (pin_numbers (hide yes))
            (pin_names (offset 0) (hide yes))
            (exclude_from_sim no)
            (in_bom yes)
            (on_board yes)
            (property "Reference" "#FLG" (at 0 1.905 0) (effects (font (size 1.27 1.27)) (hide yes)))
            (property "Value" "PWR_FLAG" (at 0 3.81 0) (effects (font (size 1.27 1.27))))
            (property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
            (property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
            (property "Description" "Custom locked PWR_FLAG description" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
            (property "ki_keywords" "flag power locked" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
            (symbol "PWR_FLAG_0_0"
                (pin power_out line (at 0 0 90) (length 0)
                    (name "" (effects (font (size 1.27 1.27))))
                    (number "1" (effects (font (size 1.27 1.27))))
                )
            )
            (symbol "PWR_FLAG_0_1"
                (polyline (pts (xy 0 0) (xy 0 1.27)) (stroke (width 0) (type default)) (fill (type none)))
            )
        )
    )"##;
    let locked_symbols = SymbolLibrary::parse_with_lib_prefix(custom_pwr_flag, "power")
        .expect("parse custom power:PWR_FLAG");
    assert!(locked_symbols.get(PWR_FLAG_SYMBOL_ID).is_some());

    let (sch_locked, _) = render_kicad_schematic(&circuit, &locked_symbols, None, "pwr_flag_modes");
    assert!(SExpr::parse(&sch_locked).is_ok());
    assert!(sch_locked.contains("Custom locked PWR_FLAG description"));
    assert!(sch_locked.contains("\"flag power locked\""));
    assert_eq!(sch_locked.matches("(symbol \"power:PWR_FLAG\"").count(), 1);

    // .net and JLCPCB BOM CSV remain strictly isolated from locked power:PWR_FLAG.
    let (net_text, _) =
        render_kicad_netlist(&circuit, &locked_symbols, "pwr_flag_modes.circuit.yaml");
    assert!(!net_text.contains("PWR_FLAG"));
    assert!(!net_text.contains("#FLG"));
    let (bom_csv, _) = render_jlcpcb_bom_csv(&circuit);
    assert!(!bom_csv.contains("PWR_FLAG"));
    assert!(!bom_csv.contains("#FLG"));

    // 3. Duplicate-key guard: if a circuit component also references power:PWR_FLAG,
    //    `(lib_symbols ...)` must emit `(symbol "power:PWR_FLAG" ...)` only once.
    let mut circuit_with_flag_comp = circuit;
    circuit_with_flag_comp.components.push(Component::new(
        "U99",
        PWR_FLAG_SYMBOL_ID,
        "PWR_FLAG",
        None,
        AssemblyBucket::Dnp,
        Sourcing::default(),
        vec![Unit::new(
            1,
            None,
            None,
            vec![Pin::new("1", "", PinElectricalType::PowerOut)],
        )],
    ));
    let (sch_dedup, _) = render_kicad_schematic(
        &circuit_with_flag_comp,
        &locked_symbols,
        None,
        "pwr_flag_modes",
    );
    assert!(SExpr::parse(&sch_dedup).is_ok());
    assert_eq!(sch_dedup.matches("(symbol \"power:PWR_FLAG\"").count(), 1);
}

#[test]
fn export_to_dir_rejects_unsafe_board_stem_and_normalizes_fallback_circuit_name() {
    use netloom_core::error::CoreError;
    use netloom_core::model::Circuit;
    use netloom_core::symbol::SymbolLibrary;

    let circuit = Circuit::new("Audio In/Out");
    let symbols = SymbolLibrary::new();
    let dir = tempfile::tempdir().expect("tempdir");
    let out_dir = dir.path().join("exports");

    for bad_stem in ["../escape", "/tmp/pwn", "a/b", "a\\b", "C:evil", "a\0b"] {
        let err = export_to_dir(
            &circuit,
            &symbols,
            None,
            bad_stem,
            &out_dir,
            ExportOptions::default(),
        )
        .expect_err(&format!("expected unsafe board_stem {bad_stem:?} to fail"));
        assert!(
            matches!(err, CoreError::Validation(_)),
            "expected Validation error for {bad_stem:?}, got {err:?}"
        );
    }
    assert!(
        !out_dir.exists(),
        "unsafe board_stem must fail before creating out_dir or writing files"
    );

    let result = export_to_dir(
        &circuit,
        &symbols,
        None,
        "",
        &out_dir,
        ExportOptions::default(),
    )
    .expect("blank board_stem should normalize circuit.name");
    assert_eq!(result.artifacts.len(), 3);
    assert!(out_dir.join("Audio In_Out.net").is_file());
    assert!(out_dir.join("Audio In_Out.kicad_sch").is_file());
    assert!(out_dir.join("Audio In_Out_jlcpcb_bom.csv").is_file());
}
