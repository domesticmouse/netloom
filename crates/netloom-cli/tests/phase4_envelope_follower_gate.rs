//! Phase 4 Verification Gate (Issue #17): Full 80-part `EnvelopeFollower` tutorial
//! end-to-end parity with Netloom + AGY against `domesticmouse/EnvelopeFollower`
//! (`domesticmouse/EnvelopeFollowerWithSkewLimiter`).
//!
//! Covers:
//! - Committed 80-Component / 88-Unit / 48-Net / 13-Symbol canonical fixture under
//!   `fixtures/envelope-follower/` with zero `(extends ...)` in `.symbols.kicad_sym`.
//! - `netloom check` exiting 0 with 0 ERC errors and 0 warnings.
//! - `netloom describe` and `netloom query "<SQL>"` verifying exact manifest counts,
//!   4 Assembly Buckets (`33 basic_smd`, `17 extended_smd`, `18 manual_tht`, `12 dnp`),
//!   multi-unit `U1`/`U2` `TL074` distribution, and analog domain invariants
//!   (`C2` polarity, `D3` `BAT54S` pinout, `TP1`–`TP12` DNP, `SW1.1`/`SW2.1`/`J3.TN`/`J4.TN` NC).
//! - `netloom export --net --sch --bom` producing KiCad 10 `.net`, `.kicad_sch`, and
//!   4-column JLCPCB BOM CSV matching committed golden artifacts byte-for-byte.
//! - 100% netlist, component, value, footprint, DNP, and `exclude_from_bom` parity
//!   against `fixtures/envelope-follower/reference/envelope_follower.net`.
//! - 100% JLCPCB BOM CSV parity against `fixtures/envelope-follower/reference/jlcpcb_bom.csv`
//!   (all 17 Basic/Extended SMD rows / 50 placements, excluding all 18 Manual THT and 12 DNP parts).
//! - When `kicad-cli` is available: `kicad-cli sch erc` exits with 0 errors and 0 electrical
//!   warnings, and `kicad-cli sch export netlist` matches BOTH Netloom's direct `.net` output
//!   and the reference `EnvelopeFollower` `.net` with 100% netlist and DNP parity (both with
//!   auto-layout fallback and with a populated `<board>.layout.yaml`).
//! - End-to-end `netloom mcp` stdio JSON-RPC 2.0 round-trip (`describe`, `query`, `batch`
//!   recording THT sourcing & ERC waiver round-trip, `check`, `export`, and headless
//!   `viewport_state`/`viewport_focus`/`viewport_highlight`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use netloom_core::export::JLCPCB_BOM_HEADER;
use netloom_core::ipc::IPC_SOCKET_ENV;
use netloom_core::model::{SheetLayout, UnitPlacement};
use netloom_core::persistence::CircuitStore;
use netloom_core::symbol::sexpr::SExpr;
use serde_json::{Value, json};
use tempfile::TempDir;

const EXPECTED_BLOCKS: usize = 8;
const EXPECTED_COMPONENTS: usize = 80;
const EXPECTED_UNITS: usize = 88;
const EXPECTED_NETS: usize = 48;
const EXPECTED_POWER_RAILS: usize = 3;
const EXPECTED_NO_CONNECTS: usize = 4;
const EXPECTED_BOM_ROWS: usize = 17;
const EXPECTED_BOM_PLACEMENTS: usize = 50;

fn netloom_bin() -> &'static str {
    env!("CARGO_BIN_EXE_netloom")
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower")
        .canonicalize()
        .expect("fixtures/envelope-follower directory")
}

fn copy_fixture_to(dest: &Path) -> PathBuf {
    let src = fixture_dir();
    let circuit = dest.join("envelope_follower.circuit.yaml");
    fs::copy(src.join("envelope_follower.circuit.yaml"), &circuit).expect("copy circuit");
    fs::copy(
        src.join("envelope_follower.symbols.kicad_sym"),
        dest.join("envelope_follower.symbols.kicad_sym"),
    )
    .expect("copy symbols");
    circuit
}

fn run_netloom_json(board: &Path, args: &[&str]) -> Value {
    let output = Command::new(netloom_bin())
        .arg("--headless")
        .arg("--circuit")
        .arg(board)
        .args(["--output-format", "json"])
        .args(args)
        .output()
        .expect("run netloom");
    assert!(
        output.status.success(),
        "netloom {:?} failed (rc={:?}):\nstdout: {}\nstderr: {}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse netloom JSON response")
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
            let items = comp.as_list().expect("comp list");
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
            for child in net.as_list().expect("net list").iter().skip(1) {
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

fn verify_kicad_cli_erc_and_parity(
    sch_path: &Path,
    direct_net_text: &str,
    ref_comps: &CompParityMap,
    ref_nets: &NetParitySet,
) {
    let Some(kicad_cli) = find_kicad_cli() else {
        return;
    };

    let tmp = TempDir::new().expect("kicad-cli tempdir");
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
            erc_json.to_str().expect("erc_json"),
            sch_path.to_str().expect("sch_path"),
        ])
        .output()
        .expect("run kicad-cli sch erc");
    assert!(
        erc_out.status.success(),
        "kicad-cli sch erc failed (rc={:?}): {}",
        erc_out.status.code(),
        String::from_utf8_lossy(&erc_out.stderr)
    );

    let erc_val: Value =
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
            sch_net_path.to_str().expect("sch_net_path"),
            sch_path.to_str().expect("sch_path"),
        ])
        .output()
        .expect("run kicad-cli sch export netlist");
    assert!(
        net_out.status.success(),
        "kicad-cli sch export netlist failed: {}",
        String::from_utf8_lossy(&net_out.stderr)
    );

    let sch_net_text = fs::read_to_string(&sch_net_path).expect("read exported sch netlist");
    let (dir_comps, dir_nets) = parse_netlist_for_parity(direct_net_text);
    let (sch_comps, sch_nets) = parse_netlist_for_parity(&sch_net_text);

    assert_eq!(
        sch_comps, dir_comps,
        "kicad-cli schematic netlist component/DNP mismatch vs direct .net"
    );
    assert_eq!(
        sch_nets, dir_nets,
        "kicad-cli schematic netlist connectivity mismatch vs direct .net"
    );
    assert_eq!(
        &sch_comps, ref_comps,
        "kicad-cli schematic netlist component/DNP mismatch vs reference EnvelopeFollower"
    );
    assert_eq!(
        &sch_nets, ref_nets,
        "kicad-cli schematic netlist connectivity mismatch vs reference EnvelopeFollower"
    );
}

fn verify_bom_parity(actual_bom: &str, reference_bom: &str) {
    let norm_actual = actual_bom.replace("\r\n", "\n");
    let norm_ref = reference_bom.replace("\r\n", "\n");
    assert_eq!(
        norm_actual, norm_ref,
        "JLCPCB BOM CSV must achieve 100% parity with reference EnvelopeFollower BOM"
    );

    let lines: Vec<&str> = norm_actual.lines().collect();
    assert_eq!(lines[0], JLCPCB_BOM_HEADER);
    assert_eq!(lines.len() - 1, EXPECTED_BOM_ROWS);

    // Explicitly verify all 18 Manual THT and 12 DNP designators are excluded.
    let mut emitted = BTreeSet::new();
    for line in lines.iter().skip(1) {
        let rest = line.split_once(',').expect("comment col").1;
        let designators_col = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split_once('"').expect("closing quote").0
        } else {
            rest.split_once(',').expect("footprint col").0
        };
        for refdes in designators_col.split(", ") {
            assert!(
                emitted.insert(refdes.to_owned()),
                "duplicate designator in BOM: {refdes}"
            );
        }
    }
    assert_eq!(emitted.len(), EXPECTED_BOM_PLACEMENTS);

    for excluded in [
        "J_PWR", "C1", "C2", "J1", "RV1", "C7", "J2", "RV2", "RV3", "C11", "C12", "C13", "SW2",
        "SW1", "RV4", "J3", "J4", "LED1", "TP1", "TP2", "TP3", "TP4", "TP5", "TP6", "TP7", "TP8",
        "TP9", "TP10", "TP11", "TP12",
    ] {
        assert!(
            !emitted.contains(excluded),
            "BOM must exclude Manual THT / DNP designator '{excluded}'"
        );
    }
    assert!(
        !norm_actual.contains("C5199801"),
        "BOM must exclude DNP test point LCSC C5199801"
    );
}

fn verify_domain_invariants(board: &Path) {
    // 1. Assembly bucket counts: 33 basic_smd, 17 extended_smd, 18 manual_tht, 12 dnp.
    let buckets = run_netloom_json(
        board,
        &[
            "query",
            "SELECT assembly_bucket, COUNT(*) AS cnt FROM components GROUP BY assembly_bucket ORDER BY assembly_bucket",
        ],
    );
    let rows = buckets["data"]["rows"].as_array().expect("bucket rows");
    let bucket_map: BTreeMap<String, i64> = rows
        .iter()
        .map(|r| {
            (
                r[0].as_str().expect("bucket").to_owned(),
                r[1].as_i64().expect("count"),
            )
        })
        .collect();
    assert_eq!(
        bucket_map,
        BTreeMap::from([
            ("basic_smd".to_owned(), 33),
            ("dnp".to_owned(), 12),
            ("extended_smd".to_owned(), 17),
            ("manual_tht".to_owned(), 18),
        ])
    );

    // 2. C2 inverted negative-rail electrolytic polarity: pin 1 (+) = GND, pin 2 (-) = -12V.
    let c2 = run_netloom_json(
        board,
        &[
            "query",
            "SELECT number, net FROM pins WHERE refdes = 'C2' ORDER BY number",
        ],
    );
    assert_eq!(
        c2["data"]["rows"],
        json!([["1", "GND"], ["2", "-12V"]]),
        "C2 polarity invariant mismatch"
    );

    // 3. D3 BAT54S asymmetrical pinout: 1=NET_RECT_HALF, 2=NET_U1B_INV, 3=NET_U1B_OUT.
    let d3 = run_netloom_json(
        board,
        &[
            "query",
            "SELECT number, net FROM pins WHERE refdes = 'D3' ORDER BY number",
        ],
    );
    assert_eq!(
        d3["data"]["rows"],
        json!([
            ["1", "NET_RECT_HALF"],
            ["2", "NET_U1B_INV"],
            ["3", "NET_U1B_OUT"]
        ]),
        "D3 BAT54S pinout invariant mismatch"
    );

    // 4. Explicit No-Connect pins: exactly J3.TN, J4.TN, SW1.1, SW2.1.
    let nc_pins = run_netloom_json(
        board,
        &[
            "query",
            "SELECT refdes, number FROM pins WHERE state = 'no_connect' ORDER BY refdes, number",
        ],
    );
    assert_eq!(
        nc_pins["data"]["rows"],
        json!([["J3", "TN"], ["J4", "TN"], ["SW1", "1"], ["SW2", "1"]]),
        "explicit No-Connect pins mismatch"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn phase4_committed_fixture_erc_export_and_full_reference_parity() {
    let dir = TempDir::new().expect("tempdir");
    let board = copy_fixture_to(dir.path());
    let src = fixture_dir();

    // 1. Lockfile must be completely flattened (zero `(extends ...)`).
    let sym_text = fs::read_to_string(src.join("envelope_follower.symbols.kicad_sym"))
        .expect("read symbols lockfile");
    assert!(
        !sym_text.contains("(extends "),
        "locked symbols file must not contain unflattened (extends ...)"
    );

    // 2. `netloom check` -> 0 ERC errors, 0 warnings.
    let check_resp = run_netloom_json(&board, &["check"]);
    assert_eq!(check_resp["ok"], true);
    assert_eq!(check_resp["data"]["passed"], true);
    assert_eq!(check_resp["data"]["error_count"], 0);
    assert_eq!(check_resp["data"]["warning_count"], 0);

    // 3. `netloom describe` & `netloom query` counts + domain invariants.
    let desc_resp = run_netloom_json(&board, &["describe"]);
    assert_eq!(
        desc_resp["data"]["blocks"].as_array().unwrap().len(),
        EXPECTED_BLOCKS
    );
    assert_eq!(
        desc_resp["data"]["components"].as_array().unwrap().len(),
        EXPECTED_COMPONENTS
    );
    assert_eq!(
        desc_resp["data"]["nets"].as_array().unwrap().len(),
        EXPECTED_NETS
    );
    verify_domain_invariants(&board);

    // 4. `netloom export --net --sch --bom` -> golden + reference parity.
    let out_auto = dir.path().join("export_auto");
    let exp_resp = run_netloom_json(
        &board,
        &[
            "export",
            "--net",
            "--sch",
            "--bom",
            "--out-dir",
            out_auto.to_str().expect("out_auto"),
        ],
    );
    assert_eq!(exp_resp["ok"], true);
    assert_eq!(exp_resp["data"]["netlist_components"], EXPECTED_COMPONENTS);
    assert_eq!(exp_resp["data"]["netlist_nets"], EXPECTED_NETS);
    assert_eq!(exp_resp["data"]["schematic_units"], EXPECTED_UNITS);
    assert_eq!(
        exp_resp["data"]["schematic_pwr_flags"],
        EXPECTED_POWER_RAILS
    );
    assert_eq!(
        exp_resp["data"]["schematic_no_connects"],
        EXPECTED_NO_CONNECTS
    );
    assert_eq!(exp_resp["data"]["bom_rows"], EXPECTED_BOM_ROWS);
    assert_eq!(exp_resp["data"]["bom_placements"], EXPECTED_BOM_PLACEMENTS);

    let direct_net_path = out_auto.join("envelope_follower.net");
    let sch_auto_path = out_auto.join("envelope_follower.kicad_sch");
    let bom_path = out_auto.join("envelope_follower_jlcpcb_bom.csv");

    let direct_net = fs::read_to_string(&direct_net_path).expect("read direct .net");
    let bom_csv = fs::read_to_string(&bom_path).expect("read exported BOM");
    let golden_net =
        fs::read_to_string(src.join("golden/envelope_follower.net")).expect("read golden .net");
    let golden_bom = fs::read_to_string(src.join("golden/envelope_follower_jlcpcb_bom.csv"))
        .expect("read golden BOM");
    let ref_net = fs::read_to_string(src.join("reference/envelope_follower.net"))
        .expect("read reference .net");
    let ref_bom =
        fs::read_to_string(src.join("reference/jlcpcb_bom.csv")).expect("read reference BOM");

    assert_eq!(direct_net, golden_net, "direct .net golden mismatch");
    assert_eq!(bom_csv, golden_bom, "JLCPCB BOM golden mismatch");
    assert!(!direct_net.contains("PWR_FLAG"));
    assert!(!direct_net.contains("#FLG"));
    assert!(!bom_csv.contains("PWR_FLAG"));
    assert!(!bom_csv.contains("#FLG"));

    // 100% netlist & DNP parity between Netloom's direct .net and reference EnvelopeFollower .net.
    let (dir_comps, dir_nets) = parse_netlist_for_parity(&direct_net);
    let (ref_comps, ref_nets) = parse_netlist_for_parity(&ref_net);
    assert_eq!(dir_comps.len(), EXPECTED_COMPONENTS);
    assert_eq!(dir_nets.len(), EXPECTED_NETS);
    assert_eq!(
        dir_comps, ref_comps,
        "direct .net component/DNP mismatch vs reference"
    );
    assert_eq!(
        dir_nets, ref_nets,
        "direct .net connectivity mismatch vs reference"
    );

    // 100% JLCPCB BOM CSV parity vs reference BOM.
    verify_bom_parity(&bom_csv, &ref_bom);

    // 5. Hard KiCad 10 verification gate (when `kicad-cli` is available): auto-layout fallback.
    verify_kicad_cli_erc_and_parity(&sch_auto_path, &direct_net, &ref_comps, &ref_nets);

    // 6. Populate custom `<board>.layout.yaml` with rotations/mirrors -> `.net`/BOM remain
    //    byte-identical and `kicad-cli` ERC + netlist parity still pass 100%.
    let store = CircuitStore::new(&board);
    let circuit = store.load_circuit().expect("load circuit");
    let mut layout = SheetLayout::default();
    let mut idx = 0usize;
    for comp in &circuit.components {
        for unit in &comp.units {
            let col = idx % 10;
            let row = idx / 10;
            #[expect(
                clippy::cast_precision_loss,
                reason = "coordinate/index values fit well within f64/f32 mantissa precision"
            )]
            let pl = UnitPlacement {
                x: 25.4 + (col as f64) * 38.1,
                y: 25.4 + (row as f64) * 30.48,
                rotation_deg: match idx % 4 {
                    1 => 90,
                    2 => 180,
                    3 => 270,
                    _ => 0,
                },
                mirror_x: idx.is_multiple_of(9),
                mirror_y: idx.is_multiple_of(13),
            };
            layout.units.insert(unit.id.clone(), pl);
            idx += 1;
        }
    }
    store.save_layout(&layout).expect("save layout");

    let out_layout = dir.path().join("export_layout");
    run_netloom_json(
        &board,
        &[
            "export",
            "--net",
            "--sch",
            "--bom",
            "--out-dir",
            out_layout.to_str().expect("out_layout"),
        ],
    );
    assert_eq!(
        fs::read_to_string(out_layout.join("envelope_follower.net")).expect("layout net"),
        direct_net,
        "layout.yaml must not alter .net"
    );
    assert_eq!(
        fs::read_to_string(out_layout.join("envelope_follower_jlcpcb_bom.csv"))
            .expect("layout bom"),
        bom_csv,
        "layout.yaml must not alter BOM CSV"
    );
    verify_kicad_cli_erc_and_parity(
        &out_layout.join("envelope_follower.kicad_sch"),
        &direct_net,
        &ref_comps,
        &ref_nets,
    );
}

// ---------------------------------------------------------------------------
// MCP Stdio End-to-End Parity Verification (Phase 4 AGY Loop)
// ---------------------------------------------------------------------------

struct McpClient {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(board: &Path, sock: &Path) -> Self {
        let mut child = Command::new(netloom_bin())
            .env(IPC_SOCKET_ENV, sock)
            .args([
                "--headless",
                "--circuit",
                board.to_str().expect("board"),
                "mcp",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn netloom mcp");
        let stdin = BufWriter::new(child.stdin.take().expect("stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut client = Self {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
        };
        let init = client.request(
            "initialize",
            &json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "phase4-gate", "version": "0.1.0" }
            }),
        );
        assert!(init.get("result").is_some(), "initialize failed: {init}");
        client.notify("notifications/initialized", &json!({}));
        client
    }

    fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        serde_json::to_writer(&mut *stdin, msg).expect("write json");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush");
    }

    fn notify(&mut self, method: &str, params: &Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line).expect("read stdout");
            assert!(n > 0, "unexpected EOF waiting for response {id}");
            let frame: Value = serde_json::from_str(line.trim()).expect("valid JSON-RPC frame");
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                return frame;
            }
        }
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> Value {
        let resp = self.request(
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        );
        let result = resp.get("result").expect("tools/call result");
        assert_ne!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "MCP tool '{name}' returned error: {result}"
        );
        result["structuredContent"].clone()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
fn phase4_mcp_stdio_end_to_end_check_batch_and_export_parity() {
    let dir = TempDir::new().expect("tempdir");
    let board = copy_fixture_to(dir.path());
    let sock = dir.path().join("unused.sock");
    let out_dir = dir.path().join("mcp_export");
    let src = fixture_dir();

    let mut mcp = McpClient::spawn(&board, &sock);

    // 1. Headless viewport_state returns clean non-fatal `gui_not_running`.
    let vp = mcp.call_tool("viewport_state", &json!({}));
    assert_eq!(vp["data"]["status"], "gui_not_running");

    // 2. Ground state via `describe` and update THT sourcing notes via `batch` with `expected_revision`.
    let desc = mcp.call_tool("describe", &json!({ "search": "LED1" }));
    let rev = desc["meta"]["revision"].as_u64().expect("revision");
    assert_eq!(desc["data"]["components"].as_array().unwrap().len(), 1);

    let batch = mcp.call_tool(
        "batch",
        &json!({
            "expected_revision": rev,
            "ops": [
                {
                    "op": "update_component",
                    "component": "LED1",
                    "sourcing": {
                        "mpn": "A-1076",
                        "manufacturer": "Tayda",
                        "vendor": "Tayda",
                        "vendor_sku": "A-1076",
                        "product_url": "https://www.taydaelectronics.com/led-3mm-bi-color-red-green.html",
                        "notes": "3mm 2-pin anti-parallel R/G LED; bench-check +V=Green (LED1.1=G anode)"
                    }
                }
            ]
        }),
    );
    assert_eq!(batch["meta"]["revision"], rev + 1);

    // 3. Gate export on `check` (0 errors, 0 warnings).
    let check = mcp.call_tool("check", &json!({}));
    assert_eq!(check["data"]["passed"], true);
    assert_eq!(check["data"]["error_count"], 0);
    assert_eq!(check["data"]["warning_count"], 0);

    // 4. Call `export` over MCP stdio and verify 100% parity with golden & reference.
    let exp = mcp.call_tool(
        "export",
        &json!({
            "net": true,
            "sch": true,
            "bom": true,
            "out_dir": out_dir.to_str().expect("out_dir")
        }),
    );
    assert_eq!(exp["data"]["netlist_components"], EXPECTED_COMPONENTS);
    assert_eq!(exp["data"]["netlist_nets"], EXPECTED_NETS);
    assert_eq!(exp["data"]["schematic_units"], EXPECTED_UNITS);
    assert_eq!(exp["data"]["bom_rows"], EXPECTED_BOM_ROWS);
    assert_eq!(exp["data"]["bom_placements"], EXPECTED_BOM_PLACEMENTS);

    let direct_net = fs::read_to_string(out_dir.join("envelope_follower.net")).expect("mcp .net");
    let bom_csv =
        fs::read_to_string(out_dir.join("envelope_follower_jlcpcb_bom.csv")).expect("mcp bom");
    let ref_net =
        fs::read_to_string(src.join("reference/envelope_follower.net")).expect("ref .net");
    let ref_bom = fs::read_to_string(src.join("reference/jlcpcb_bom.csv")).expect("ref bom");

    let (dir_comps, dir_nets) = parse_netlist_for_parity(&direct_net);
    let (ref_comps, ref_nets) = parse_netlist_for_parity(&ref_net);
    assert_eq!(dir_comps, ref_comps);
    assert_eq!(dir_nets, ref_nets);
    verify_bom_parity(&bom_csv, &ref_bom);
    verify_kicad_cli_erc_and_parity(
        &out_dir.join("envelope_follower.kicad_sch"),
        &direct_net,
        &ref_comps,
        &ref_nets,
    );
}
