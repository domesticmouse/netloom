//! End-to-end CLI integration tests covering Issue #1's verification gate:
//! - Multi-unit Circuit construction via `netloom batch` (`--file` and `--stdin`)
//! - Optimistic concurrency `CONFLICT` on stale `--expected-revision`
//! - Lossless round-trip through `<board>.circuit.yaml`
//! - `netloom describe --search` in `human` and `agent` presets, plus `text`, `json`, and `jsonl`.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use netloom_core::error::ErrorCode;
use netloom_core::persistence::CircuitStore;
use netloom_core::protocol::{ExecutionMode, Response, ResponseData};
use tempfile::TempDir;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

fn initial_batch_json() -> &'static str {
    r#"{
      "ops": [
        { "op": "add_block", "name": "power_supply", "description": "Dual +/-12V rail" },
        { "op": "add_block", "name": "input_preamp", "description": "Input buffer stage" },
        {
          "op": "add_component",
          "refdes": "U1",
          "symbol_id": "Amplifier_Operational:TL074",
          "value": "TL074",
          "footprint": "Package_SO:SOIC-14_3.9x8.7mm_P1.27mm",
          "assembly_bucket": "extended_smd",
          "sourcing": {
            "lcsc": "C6972",
            "mpn": "TL074CDR",
            "manufacturer": "Texas Instruments",
            "vendor": "LCSC",
            "vendor_sku": "C6972",
            "product_url": "https://www.lcsc.com/product-detail/C6972.html",
            "datasheet_url": "https://datasheet.lcsc.com/C6972.pdf",
            "datasheet_path": "datasheets/C6972.pdf",
            "notes": "Quad JFET op-amp"
          },
          "units": [
            {
              "unit_number": 1,
              "name": "A",
              "block": "input_preamp",
              "pins": [
                { "number": "3", "name": "+", "electrical_type": "input" },
                { "number": "2", "name": "-", "electrical_type": "input" },
                { "number": "1", "name": "OUT", "electrical_type": "output" }
              ]
            },
            {
              "unit_number": 5,
              "name": "E",
              "block": "power_supply",
              "pins": [
                { "number": "4", "name": "V+", "electrical_type": "power_in" },
                { "number": "11", "name": "V-", "electrical_type": "power_in" }
              ]
            }
          ]
        },
        {
          "op": "add_component",
          "refdes": "J1",
          "symbol_id": "Connector_Audio:AudioJack2",
          "value": "PJ398SM",
          "footprint": "Connector_Audio:Jack_3.5mm_QingPu_WQP-PJ398SM_Vertical",
          "assembly_bucket": "manual_tht",
          "sourcing": {
            "vendor": "Thonk",
            "vendor_sku": "PJ398SM",
            "product_url": "https://www.thonk.co.uk/shop/3-5mm-jacks/",
            "notes": "Panel-mount Eurorack input jack"
          },
          "units": [
            {
              "unit_number": 1,
              "block": "input_preamp",
              "pins": [
                { "number": "T", "name": "TIP", "electrical_type": "passive" },
                { "number": "S", "name": "SLEEVE", "electrical_type": "passive" }
              ]
            }
          ]
        },
        { "op": "add_net", "name": "PRE" },
        { "op": "add_net", "name": "+12V", "net_class": "Power", "power_rail": { "externally_driven": true } },
        { "op": "add_net", "name": "GND", "net_class": "Power", "power_rail": { "externally_driven": true } },
        { "op": "connect_pin", "pin": "U1.3", "net": "PRE" },
        { "op": "connect_pin", "pin": "J1.T", "net": "PRE" },
        { "op": "connect_pin", "pin": "J1.S", "net": "GND" },
        { "op": "connect_pin", "pin": "U1.4", "net": "+12V" },
        { "op": "set_pin_no_connect", "pin": "U1.2" }
      ]
    }"#
}

#[test]
fn cli_batch_conflict_roundtrip_and_describe_presets() {
    let dir = TempDir::new().expect("temp dir");
    let board_path = dir.path().join("envelope_follower.circuit.yaml");
    let batch_file = dir.path().join("batch1.json");
    fs::write(&batch_file, initial_batch_json()).expect("write batch file");

    // 1. Construct multi-unit Circuit via `netloom batch --file --expected-revision 0 --output-format json`
    let out = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
            "batch",
            "--file",
            batch_file.to_str().unwrap(),
            "--expected-revision",
            "0",
        ])
        .output()
        .expect("run netloom batch");

    assert!(
        out.status.success(),
        "batch failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse batch JSON response");
    assert!(resp.ok);
    assert_eq!(resp.meta.mode, ExecutionMode::Headless);
    assert_eq!(resp.meta.revision, 1);
    assert!(!resp.meta.dirty);

    // Verify 3-file persistence created .circuit.yaml, .symbols.kicad_sym, and .lock
    let store = CircuitStore::new(&board_path);
    assert!(store.paths().circuit_yaml.exists());
    assert!(store.paths().symbols_kicad_sym.exists());
    assert!(store.paths().lock_file.exists());

    // 2. Verify CONFLICT on stale expected_revision via `--stdin`
    let mut child = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--expected-revision",
            "0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch --stdin");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"[{ "op": "add_net", "name": "STALE_NET" }]"#)
        .expect("write stdin");

    let conflict_out = child.wait_with_output().expect("wait for conflict batch");
    assert!(
        !conflict_out.status.success(),
        "stale revision must exit non-zero"
    );
    let conflict_resp: Response =
        serde_json::from_slice(&conflict_out.stdout).expect("parse conflict JSON response");
    assert!(!conflict_resp.ok);
    assert_eq!(conflict_resp.meta.revision, 1);
    let err = conflict_resp.error.expect("conflict error payload");
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.expected_revision, Some(0));
    assert_eq!(err.actual_revision, Some(1));

    // 3. Verify lossless round-trip through <board>.circuit.yaml
    let loaded = store.load_circuit().expect("load persisted circuit");
    assert_eq!(loaded.revision, 1);
    assert_eq!(loaded.components.len(), 2);
    assert_eq!(loaded.components[0].units.len(), 2);
    assert_eq!(loaded.nets.len(), 3);

    // 4. Verify `netloom describe` across human/agent presets and text/json/jsonl formats
    assert_describe_outputs(&board_path);
}

fn assert_describe_outputs(board_path: &std::path::Path) {
    let board = board_path.to_str().unwrap();

    // Human preset with --search TL074
    let human_out = netloom_bin()
        .args([
            "--circuit",
            board,
            "--output-preset",
            "human",
            "--output-format",
            "text",
            "describe",
            "--search",
            "TL074",
        ])
        .output()
        .expect("run describe human");
    assert!(human_out.status.success());
    let human_text = String::from_utf8(human_out.stdout).expect("utf8 human text");
    assert!(human_text.contains("U1"));
    assert!(human_text.contains("TL074"));
    assert!(human_text.contains("C6972"));
    assert!(!human_text.contains("PJ398SM"));

    // Agent preset with --search Thonk
    let agent_out = netloom_bin()
        .args([
            "--circuit",
            board,
            "--output-preset",
            "agent",
            "--output-format",
            "text",
            "describe",
            "--search",
            "Thonk",
        ])
        .output()
        .expect("run describe agent");
    assert!(agent_out.status.success());
    let agent_text = String::from_utf8(agent_out.stdout).expect("utf8 agent text");
    assert!(agent_text.contains("circuit=envelope_follower"));
    assert!(agent_text.contains("component J1"));
    assert!(agent_text.contains("vendor=Thonk"));
    assert!(!agent_text.contains("component U1"));

    // JSONL format
    let stream_out = netloom_bin()
        .args(["--circuit", board, "--output-format", "jsonl", "describe"])
        .output()
        .expect("run describe jsonl");
    assert!(stream_out.status.success());
    let stream_text = String::from_utf8(stream_out.stdout).expect("utf8 jsonl");
    let lines: Vec<&str> = stream_text.lines().collect();
    assert!(
        lines.len() >= 6,
        "expected meta + blocks + components + nets lines, got: {lines:?}"
    );
    for line in lines {
        let _: serde_json::Value =
            serde_json::from_str(line).expect("each jsonl line must be valid JSON");
    }

    // JSON format
    let envelope_out = netloom_bin()
        .args(["--circuit", board, "--output-format", "json", "describe"])
        .output()
        .expect("run describe json");
    assert!(envelope_out.status.success());
    let desc_resp: Response =
        serde_json::from_slice(&envelope_out.stdout).expect("parse describe json");
    assert!(desc_resp.ok);
    let Some(ResponseData::Describe(desc)) = desc_resp.data else {
        panic!("expected Describe payload");
    };
    assert_eq!(desc.summary.components, 2);
    assert_eq!(desc.summary.units, 3);
    assert_eq!(desc.summary.power_rails, 2);
}
