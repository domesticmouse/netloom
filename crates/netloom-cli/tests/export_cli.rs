//! Integration tests for `netloom export [--net] [--sch] [--bom] [--out-dir <dir>]`
//! covering headless disk mode, layout invariance, output formats, and live `AF_UNIX` IPC.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn netloom_bin() -> &'static str {
    env!("CARGO_BIN_EXE_netloom")
}

fn u1_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1")
        .canonicalize()
        .expect("u1 fixture dir")
}

fn copy_u1_board(dest_dir: &Path) -> PathBuf {
    let src = u1_fixture_dir();
    let circuit = dest_dir.join("envelope_follower_u1.circuit.yaml");
    fs::copy(src.join("envelope_follower_u1.circuit.yaml"), &circuit).expect("copy circuit");
    fs::copy(
        src.join("envelope_follower_u1.symbols.kicad_sym"),
        dest_dir.join("envelope_follower_u1.symbols.kicad_sym"),
    )
    .expect("copy symbols");
    circuit
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn cli_export_headless_default_and_individual_formats() {
    let dir = tempfile::tempdir().unwrap();
    let board = copy_u1_board(dir.path());
    let out_default = dir.path().join("out_default");

    // 1. Default (no --net/--sch/--bom flags) exports .net, .kicad_sch, and JLCPCB BOM CSV in JSON mode.
    let output = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "json",
            "export",
            "--out-dir",
            out_default.to_str().unwrap(),
        ])
        .output()
        .expect("run netloom export");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let resp: Value = serde_json::from_slice(&output.stdout).expect("parse JSON response");
    assert_eq!(resp["ok"], true);
    assert_eq!(resp["meta"]["mode"], "headless");
    assert_eq!(resp["data"]["kind"], "export");
    assert_eq!(resp["data"]["netlist_components"], 35);
    assert_eq!(resp["data"]["netlist_nets"], 23);
    assert_eq!(resp["data"]["schematic_units"], 39);
    assert_eq!(resp["data"]["schematic_pwr_flags"], 3);
    assert_eq!(resp["data"]["schematic_no_connects"], 1);
    assert_eq!(resp["data"]["bom_rows"], 10);
    assert_eq!(resp["data"]["bom_placements"], 23);
    assert_eq!(resp["data"]["artifacts"].as_array().unwrap().len(), 3);

    let golden_dir = u1_fixture_dir().join("golden");
    assert_eq!(
        fs::read(out_default.join("envelope_follower_u1.net")).unwrap(),
        fs::read(golden_dir.join("envelope_follower_u1.net")).unwrap()
    );
    assert!(out_default.join("envelope_follower_u1.kicad_sch").exists());
    assert_eq!(
        fs::read(out_default.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        fs::read(golden_dir.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap()
    );

    // 2. --net only writes only .net
    let out_net = dir.path().join("out_net");
    let net_out = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "agent",
            "export",
            "--net",
            "--out-dir",
            out_net.to_str().unwrap(),
        ])
        .output()
        .expect("run netloom export --net");
    assert!(net_out.status.success());
    let net_stdout = String::from_utf8_lossy(&net_out.stdout);
    assert!(net_stdout.contains("netlist_components=35"));
    assert!(out_net.join("envelope_follower_u1.net").exists());
    assert!(!out_net.join("envelope_follower_u1_jlcpcb_bom.csv").exists());

    // 3. --bom only writes only BOM CSV
    let out_bom = dir.path().join("out_bom");
    let bom_out = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "human",
            "export",
            "--bom",
            "--out-dir",
            out_bom.to_str().unwrap(),
        ])
        .output()
        .expect("run netloom export --bom");
    assert!(bom_out.status.success());
    let bom_stdout = String::from_utf8_lossy(&bom_out.stdout);
    assert!(bom_stdout.contains("JLCPCB BOM: 10 unique lines, 23 SMD placements"));
    assert!(!out_bom.join("envelope_follower_u1.net").exists());
    assert!(out_bom.join("envelope_follower_u1_jlcpcb_bom.csv").exists());

    // 4. --sch only writes only .kicad_sch
    let out_sch = dir.path().join("out_sch");
    let sch_out = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "json",
            "export",
            "--sch",
            "--out-dir",
            out_sch.to_str().unwrap(),
        ])
        .output()
        .expect("run netloom export --sch");
    assert!(
        sch_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&sch_out.stderr)
    );
    let sch_resp: Value = serde_json::from_slice(&sch_out.stdout).expect("parse sch JSON");
    assert_eq!(sch_resp["ok"], true);
    assert_eq!(sch_resp["data"]["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(sch_resp["data"]["artifacts"][0]["kind"], "schematic");
    assert_eq!(sch_resp["data"]["schematic_units"], 39);
    assert_eq!(sch_resp["data"]["schematic_pwr_flags"], 3);
    assert_eq!(sch_resp["data"]["schematic_no_connects"], 1);
    assert!(out_sch.join("envelope_follower_u1.kicad_sch").exists());
    assert!(!out_sch.join("envelope_follower_u1.net").exists());
    assert!(!out_sch.join("envelope_follower_u1_jlcpcb_bom.csv").exists());
}

#[test]
fn cli_export_is_byte_identical_across_layout_mutation_and_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let board = copy_u1_board(dir.path());
    let layout_path = dir.path().join("envelope_follower_u1.layout.yaml");

    let out_a = dir.path().join("out_a");
    let status_a = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "export",
            "--out-dir",
            out_a.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status_a.success());

    // Write a mutated layout.yaml sidecar
    fs::write(
        &layout_path,
        "schema_version: 1\nunits:\n  unt_fake:\n    x: 123.4\n    y: 567.8\n    rotation: 180\n",
    )
    .unwrap();

    let out_b = dir.path().join("out_b");
    let status_b = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "export",
            "--out-dir",
            out_b.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status_b.success());

    // Delete layout.yaml
    fs::remove_file(&layout_path).unwrap();

    let out_c = dir.path().join("out_c");
    let status_c = Command::new(netloom_bin())
        .args([
            "--headless",
            "--circuit",
            board.to_str().unwrap(),
            "export",
            "--out-dir",
            out_c.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status_c.success());

    assert_eq!(
        fs::read(out_a.join("envelope_follower_u1.net")).unwrap(),
        fs::read(out_b.join("envelope_follower_u1.net")).unwrap()
    );
    assert_eq!(
        fs::read(out_a.join("envelope_follower_u1.net")).unwrap(),
        fs::read(out_c.join("envelope_follower_u1.net")).unwrap()
    );
    assert_eq!(
        fs::read(out_a.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        fs::read(out_b.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap()
    );
    assert_eq!(
        fs::read(out_a.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap(),
        fs::read(out_c.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap()
    );
}
