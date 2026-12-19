//! Integration tests for `netloom init [--adopt]` covering default and custom paths,
//! nested subdirectories, output formats, collision safety, sibling adoption, and path validation.

use std::fs;
use std::process::Command;

use netloom_core::persistence::EMPTY_SYMBOL_LIB;
use serde_json::Value;

fn netloom_bin() -> &'static str {
    env!("CARGO_BIN_EXE_netloom")
}

#[test]
fn init_creates_default_main_circuit_and_symbols() {
    let dir = tempfile::tempdir().unwrap();

    let out = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args(["--output-preset", "human", "init"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "expected success: stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Initialized main.circuit.yaml (name: main)."));
    assert!(stdout.contains("created: main.symbols.kicad_sym"));

    let yaml = fs::read_to_string(dir.path().join("main.circuit.yaml")).unwrap();
    assert!(yaml.contains("name: main"));
    assert!(yaml.contains("revision: 0"));
    assert_eq!(
        fs::read_to_string(dir.path().join("main.symbols.kicad_sym")).unwrap(),
        EMPTY_SYMBOL_LIB
    );
}

#[test]
fn init_custom_nested_path_and_json_jsonl_outputs() {
    let dir = tempfile::tempdir().unwrap();

    let out = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args(["--output-format", "json", "--circuit", "boards/vco", "init"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["kind"], "init");
    assert_eq!(parsed["data"]["name"], "vco");
    assert_eq!(parsed["data"]["circuit_yaml"], "boards/vco.circuit.yaml");
    assert_eq!(parsed["data"]["created_symbols"], true);

    let out_jsonl = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args([
            "--output-format",
            "jsonl",
            "--circuit",
            "boards/lfo.circuit.yaml",
            "init",
        ])
        .output()
        .unwrap();
    assert!(out_jsonl.status.success());
    let lines: Vec<&str> = std::str::from_utf8(&out_jsonl.stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(lines.len(), 2);
    let rec: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(rec["kind"], "init");
    assert_eq!(rec["data"]["name"], "lfo");
}

#[test]
fn init_fails_on_existing_circuit_without_touching_disk() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("main.circuit.yaml");
    let original = "schema_version: 1\nname: keep\nrevision: 2\n";
    fs::write(&existing, original).unwrap();

    let out = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args(["--output-format", "json", "init"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["code"], "CONFLICT");
    assert!(
        parsed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("circuit already exists: main.circuit.yaml")
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), original);
    assert!(!dir.path().join("main.circuit.yaml.lock").exists());
}

#[test]
fn init_rejects_existing_siblings_with_quoted_adopt_hint_and_adopts_with_flag() {
    let dir = tempfile::tempdir().unwrap();
    let custom_sym = dir.path().join("My Board.symbols.kicad_sym");
    let custom_content = "(kicad_symbol_lib (version 20241209))\n";
    fs::write(&custom_sym, custom_content).unwrap();

    // Reject without --adopt and quote path with spaces in hint
    let out = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args([
            "--output-format",
            "json",
            "--circuit",
            "My Board.circuit.yaml",
            "init",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["code"], "CONFLICT");
    let err_msg = parsed["error"]["message"].as_str().unwrap();
    assert!(
        err_msg.contains("My Board.symbols.kicad_sym"),
        "expected sibling listed in error message: {err_msg}"
    );
    assert!(
        err_msg.contains("netloom --circuit 'My Board.circuit.yaml' init --adopt"),
        "expected shell-quoted adopt hint in error message: {err_msg}"
    );
    assert!(!dir.path().join("My Board.circuit.yaml.lock").exists());
    assert!(!dir.path().join("My Board.circuit.yaml").exists());

    // Default main.circuit.yaml sibling hint uses concise `netloom init --adopt`
    fs::write(dir.path().join("main.layout.yaml"), "schema_version: 1\n").unwrap();
    let out_default = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args(["--output-format", "json", "init"])
        .output()
        .unwrap();
    assert!(!out_default.status.success());
    let parsed_default: Value = serde_json::from_slice(&out_default.stdout).unwrap();
    assert!(
        parsed_default["error"]["message"]
            .as_str()
            .unwrap()
            .contains("run 'netloom init --adopt' to adopt them")
    );

    // Adopt preserves existing custom symbol file
    let out_adopt = Command::new(netloom_bin())
        .current_dir(dir.path())
        .args([
            "--output-format",
            "json",
            "--circuit",
            "My Board.circuit.yaml",
            "init",
            "--adopt",
        ])
        .output()
        .unwrap();
    assert!(out_adopt.status.success());
    let parsed_adopt: Value = serde_json::from_slice(&out_adopt.stdout).unwrap();
    assert_eq!(parsed_adopt["ok"], true);
    assert_eq!(parsed_adopt["data"]["created_symbols"], false);
    assert_eq!(
        parsed_adopt["data"]["adopted_siblings"],
        serde_json::json!(["My Board.symbols.kicad_sym"])
    );
    assert_eq!(fs::read_to_string(&custom_sym).unwrap(), custom_content);
    assert!(dir.path().join("My Board.circuit.yaml").exists());
}

#[test]
fn init_rejects_invalid_and_directory_paths() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("subdir")).unwrap();

    for bad in [".", "..", "foo/.", "boards/.circuit.yaml", "subdir"] {
        let out = Command::new(netloom_bin())
            .current_dir(dir.path())
            .args(["--output-format", "json", "--circuit", bad, "init"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "expected {bad:?} to fail");
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["error"]["code"], "VALIDATION");
    }
}
