//! End-to-end CLI integration test covering Issue #2's verification gate:
//! - `netloom symbol refresh` ingesting KiCad 10 library dir (`TL074` extending `LM2902`),
//!   project-local `.kicad_sym` file, and inline pin-only custom Symbol Definition
//! - Deterministic atomic write of `<board>.symbols.kicad_sym` with zero `(extends ...)`
//! - Complete deletion of all external library sources followed by 100% offline `netloom batch`
//!   eagerly instantiating all 5 `TL074` units / 14 pins and custom/local component pins
//! - 100% offline reload and idempotent `netloom symbol refresh`.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use netloom_core::model::{PinElectricalType, PinState};
use netloom_core::persistence::CircuitStore;
use netloom_core::protocol::{Response, ResponseData};
use tempfile::TempDir;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

const AMPLIFIER_OP_LIB: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "LM2902"
		(pin_names (offset 0.127))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "U" (at 0 5.08 0) (effects (font (size 1.27 1.27))))
		(property "Value" "LM2902" (at 0 -5.08 0) (effects (font (size 1.27 1.27))))
		(symbol "LM2902_1_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin output line (at 7.62 0 180) (length 2.54) (name "" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 -2.54 0) (length 2.54) (name "-" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "+" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
		)
		(symbol "LM2902_2_1"
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "+" (effects (font (size 1.27 1.27)))) (number "5" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 -2.54 0) (length 2.54) (name "-" (effects (font (size 1.27 1.27)))) (number "6" (effects (font (size 1.27 1.27)))))
			(pin output line (at 7.62 0 180) (length 2.54) (name "" (effects (font (size 1.27 1.27)))) (number "7" (effects (font (size 1.27 1.27)))))
		)
		(symbol "LM2902_3_1"
			(pin output line (at 7.62 0 180) (length 2.54) (name "" (effects (font (size 1.27 1.27)))) (number "8" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 -2.54 0) (length 2.54) (name "-" (effects (font (size 1.27 1.27)))) (number "9" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "+" (effects (font (size 1.27 1.27)))) (number "10" (effects (font (size 1.27 1.27)))))
		)
		(symbol "LM2902_4_1"
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "+" (effects (font (size 1.27 1.27)))) (number "12" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 -2.54 0) (length 2.54) (name "-" (effects (font (size 1.27 1.27)))) (number "13" (effects (font (size 1.27 1.27)))))
			(pin output line (at 7.62 0 180) (length 2.54) (name "" (effects (font (size 1.27 1.27)))) (number "14" (effects (font (size 1.27 1.27)))))
		)
		(symbol "LM2902_5_1"
			(pin power_in line (at -2.54 7.62 270) (length 3.81) (name "V+" (effects (font (size 1.27 1.27)))) (number "4" (effects (font (size 1.27 1.27)))))
			(pin power_in line (at -2.54 -7.62 90) (length 3.81) (name "V-" (effects (font (size 1.27 1.27)))) (number "11" (effects (font (size 1.27 1.27)))))
		)
	)
	(symbol "TL074"
		(extends "LM2902")
		(property "Value" "TL074" (at 0 -5.08 0) (effects (font (size 1.27 1.27))))
	)
)"#;

const LOCAL_EASYEDA_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "easyeda2kicad")
	(symbol "LM13700M"
		(property "Reference" "U" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(property "Value" "LM13700M" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(symbol "LM13700M_1_1"
			(rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type background)))
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "I_ABC" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin output line (at 7.62 0 180) (length 2.54) (name "OUT" (effects (font (size 1.27 1.27)))) (number "5" (effects (font (size 1.27 1.27)))))
		)
	)
)"#;

const CUSTOM_SYMBOL_JSON: &str = r#"{
  "symbol_id": "Custom:PJ398SM",
  "reference_prefix": "J",
  "value": "PJ398SM",
  "description": "3.5mm switched Eurorack jack",
  "units": [
    {
      "unit_number": 1,
      "pins": [
        { "number": "T", "name": "TIP", "electrical_type": "passive" },
        { "number": "TN", "name": "SWITCH", "electrical_type": "passive" },
        { "number": "S", "name": "SLEEVE", "electrical_type": "passive" }
      ]
    }
  ]
}"#;

const OFFLINE_BATCH_JSON: &str = r#"{
  "ops": [
    { "op": "add_block", "name": "input_preamp" },
    { "op": "add_block", "name": "power_supply" },
    {
      "op": "add_component",
      "refdes": "U1",
      "symbol_id": "Amplifier_Operational:TL074",
      "value": "TL074",
      "footprint": "Package_SO:SOIC-14_3.9x8.7mm_P1.27mm",
      "assembly_bucket": "extended_smd",
      "units": [
        { "unit_number": 1, "block": "input_preamp" },
        { "unit_number": 5, "block": "power_supply" }
      ]
    },
    {
      "op": "add_component",
      "refdes": "U2",
      "symbol_id": "EasyEDA:LM13700M",
      "value": "LM13700M",
      "assembly_bucket": "extended_smd"
    },
    {
      "op": "add_component",
      "refdes": "J1",
      "symbol_id": "Custom:PJ398SM",
      "value": "PJ398SM",
      "assembly_bucket": "manual_tht"
    },
    { "op": "add_net", "name": "PRE" },
    { "op": "add_net", "name": "+12V", "power_rail": { "drive": "external" } },
    { "op": "add_net", "name": "GND", "power_rail": { "drive": "external" } },
    { "op": "connect_pin", "pin": "U1.3", "net": "PRE" },
    { "op": "connect_pin", "pin": "U1.4", "net": "+12V" },
    { "op": "connect_pin", "pin": "J1.T", "net": "PRE" },
    { "op": "connect_pin", "pin": "J1.S", "net": "GND" }
  ]
}"#;

#[test]
fn cli_symbol_refresh_and_100_percent_offline_multi_unit_instantiation() {
    let board_dir = TempDir::new().expect("board temp dir");
    let external_dir = TempDir::new().expect("external libs temp dir");

    let kicad_dir = external_dir.path().join("kicad");
    fs::create_dir_all(&kicad_dir).expect("mkdir kicad");
    fs::write(
        kicad_dir.join("Amplifier_Operational.kicad_sym"),
        AMPLIFIER_OP_LIB,
    )
    .expect("write Amplifier_Operational.kicad_sym");

    let local_sym = external_dir.path().join("EasyEDA.kicad_sym");
    fs::write(&local_sym, LOCAL_EASYEDA_SYM).expect("write local EasyEDA.kicad_sym");

    let custom_json = external_dir.path().join("custom_jack.json");
    fs::write(&custom_json, CUSTOM_SYMBOL_JSON).expect("write custom_jack.json");

    let board_path = board_dir.path().join("env_follower.circuit.yaml");

    // 1. Refresh lockfile from KiCad lib dir + local .kicad_sym + inline custom symbol JSON
    let refresh_out = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "symbol",
            "refresh",
            "--kicad-lib-dir",
            kicad_dir.to_str().unwrap(),
            "--local-sym",
            local_sym.to_str().unwrap(),
            "--custom-symbol-file",
            custom_json.to_str().unwrap(),
            "--symbol",
            "Amplifier_Operational:TL074",
            "--symbol",
            "EasyEDA:LM13700M",
        ])
        .output()
        .expect("run netloom symbol refresh");

    assert!(
        refresh_out.status.success(),
        "symbol refresh failed: stdout={} stderr={}",
        String::from_utf8_lossy(&refresh_out.stdout),
        String::from_utf8_lossy(&refresh_out.stderr)
    );
    let resp: Response =
        serde_json::from_slice(&refresh_out.stdout).expect("parse symbol refresh JSON");
    assert!(resp.ok);
    let Some(ResponseData::SymbolRefresh(report)) = resp.data else {
        panic!("expected SymbolRefresh response data");
    };
    assert_eq!(report.total_locked, 3);
    assert_eq!(report.materialized_custom, vec!["Custom:PJ398SM"]);

    let store = CircuitStore::new(&board_path);
    let lockfile_before = store
        .load_symbols()
        .expect("load symbols")
        .expect("lockfile must exist");
    assert!(!lockfile_before.contains("(extends"));
    assert!(lockfile_before.contains("\"Amplifier_Operational:TL074\""));
    assert!(lockfile_before.contains("\"EasyEDA:LM13700M\""));
    assert!(lockfile_before.contains("\"Custom:PJ398SM\""));

    // 2. Delete ALL external library sources to prove 100% offline execution!
    drop(external_dir);

    // 3. Instantiate Components via `netloom batch --stdin` with zero pins/units supplied
    run_batch_stdin(&board_path, OFFLINE_BATCH_JSON);

    // 4. Verify offline reload of Circuit has all 5 TL074 units (14 pins), local U2, and custom J1
    assert_offline_loaded_circuit(&store);

    // 5. Idempotent offline `netloom symbol refresh` with no external paths preserves lockfile bytes
    let offline_refresh = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "text",
            "symbol",
            "refresh",
        ])
        .output()
        .expect("run offline symbol refresh");
    assert!(
        offline_refresh.status.success(),
        "offline symbol refresh failed: {}",
        String::from_utf8_lossy(&offline_refresh.stdout)
    );
    let lockfile_after = store
        .load_symbols()
        .expect("load symbols after")
        .expect("lockfile exists");
    assert_eq!(lockfile_before, lockfile_after);
}

fn run_batch_stdin(board_path: &std::path::Path, payload: &str) {
    let mut child = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "batch",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn batch");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.as_bytes())
        .expect("write batch stdin");
    let batch_out = child.wait_with_output().expect("wait batch");
    assert!(
        batch_out.status.success(),
        "offline batch failed: stdout={} stderr={}",
        String::from_utf8_lossy(&batch_out.stdout),
        String::from_utf8_lossy(&batch_out.stderr)
    );
}

fn assert_offline_loaded_circuit(store: &CircuitStore) {
    let loaded = store.load_circuit().expect("load circuit offline");
    assert_eq!(loaded.components.len(), 3);

    let u1 = loaded
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("U1");
    assert_eq!(u1.units.len(), 5);
    assert_eq!(u1.units.iter().map(|u| u.pins.len()).sum::<usize>(), 14);
    assert_eq!(u1.units[0].block.as_deref(), Some("input_preamp"));
    assert_eq!(u1.units[4].block.as_deref(), Some("power_supply"));

    let pin4 = u1.units[4]
        .pins
        .iter()
        .find(|p| p.number == "4")
        .expect("pin 4");
    assert_eq!(pin4.name, "V+");
    assert_eq!(pin4.electrical_type, PinElectricalType::PowerIn);
    assert_eq!(pin4.state, PinState::Connected { net: "+12V".into() });

    let j1 = loaded
        .components
        .iter()
        .find(|c| c.refdes == "J1")
        .expect("J1");
    assert_eq!(j1.units.len(), 1);
    assert_eq!(j1.units[0].pins.len(), 3);
}

#[test]
#[allow(clippy::too_many_lines)]
fn cli_symbol_refresh_skip_malformed_reports_diagnostics_and_fallback_guidance() {
    let project_dir = TempDir::new().expect("project temp dir");
    let lib_dir = TempDir::new().expect("lib temp dir");
    let fallback_dir = TempDir::new().expect("fallback temp dir");

    let board_path = project_dir.path().join("partial_demo.circuit.yaml");
    let vendor_sym = lib_dir.path().join("Vendor.kicad_sym");
    fs::write(
        &vendor_sym,
        r#"(kicad_symbol_lib
  (version 20241209)
  (generator "kicad_symbol_editor")
  (symbol "GoodPart"
    (property "Reference" "R" (at 0 0 0))
    (symbol "GoodPart_1_1"
      (pin passive line (at 0 0 0) (length 2.54) (name "1") (number "1"))
    )
  )
  (symbol "BrokenPart"
    (property "Reference")
  )
)"#,
    )
    .expect("write vendor lib");

    let fallback_vendor = fallback_dir.path().join("Vendor.kicad_sym");
    fs::write(
        &fallback_vendor,
        r#"(kicad_symbol_lib
  (version 20241209)
  (symbol "BrokenPart"
    (property "Reference" "U" (at 0 0 0))
    (symbol "BrokenPart_1_1"
      (pin passive line (at 0 0 0) (length 2.54) (name "1") (number "1"))
    )
  )
)"#,
    )
    .expect("write fallback vendor lib");

    // 1. Without --skip-malformed, refresh fails strictly.
    let strict_out = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "symbol",
            "refresh",
            "--kicad-lib-dir",
            lib_dir.path().to_str().unwrap(),
            "--symbol",
            "Vendor:GoodPart",
        ])
        .output()
        .expect("run strict symbol refresh");
    assert!(!strict_out.status.success());

    // 2. With --skip-malformed, Human, Agent, and JSONL formats succeed and report BrokenPart.
    for (preset, format) in [("human", "text"), ("agent", "text"), ("agent", "jsonl")] {
        let out = netloom_bin()
            .args([
                "--circuit",
                board_path.to_str().unwrap(),
                "--output-preset",
                preset,
                "--output-format",
                format,
                "symbol",
                "refresh",
                "--kicad-lib-dir",
                lib_dir.path().to_str().unwrap(),
                "--symbol",
                "Vendor:GoodPart",
                "--skip-malformed",
            ])
            .output()
            .expect("run partial symbol refresh");
        assert!(
            out.status.success(),
            "preset={preset} format={format} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("Vendor:BrokenPart") && stdout.contains("skipped_malformed"),
            "missing diagnostic in preset={preset} format={format}: {stdout}"
        );
    }

    // 3. Requesting the malformed symbol fails with fallback guidance pointing to fallback_dir.
    let err_out = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "symbol",
            "refresh",
            "--kicad-lib-dir",
            lib_dir.path().to_str().unwrap(),
            "--kicad-lib-dir",
            fallback_dir.path().to_str().unwrap(),
            "--symbol",
            "Vendor:BrokenPart",
            "--skip-malformed",
        ])
        .output()
        .expect("run malformed requested symbol refresh");
    assert!(!err_out.status.success());
    let err_stdout = String::from_utf8_lossy(&err_out.stdout);
    assert!(
        err_stdout.contains(&format!(
            "a valid fallback is available in {}",
            fallback_vendor.display()
        )),
        "expected fallback guidance in stdout: {err_stdout}"
    );
}

#[test]
fn cli_symbol_refresh_auto_inits_missing_circuit_only_on_success() {
    let project_dir = TempDir::new().expect("project temp dir");

    // 1. Failing symbol refresh on a new stem leaves neither .circuit.yaml nor .symbols.kicad_sym
    let fail_stem = project_dir.path().join("missing_fail");
    let fail_out = netloom_bin()
        .args([
            "--circuit",
            fail_stem.to_str().unwrap(),
            "--output-format",
            "json",
            "symbol",
            "refresh",
            "--symbol",
            "MissingLib:NoSuchPart",
        ])
        .output()
        .expect("run failing symbol refresh");
    assert!(!fail_out.status.success());
    assert!(
        !project_dir
            .path()
            .join("missing_fail.circuit.yaml")
            .exists()
    );
    assert!(
        !project_dir
            .path()
            .join("missing_fail.symbols.kicad_sym")
            .exists()
    );

    // 2. Successful symbol refresh on a new stem auto-initializes both files so describe succeeds
    let ok_stem = project_dir.path().join("auto_init");
    let ok_out = netloom_bin()
        .args([
            "--circuit",
            ok_stem.to_str().unwrap(),
            "--output-format",
            "json",
            "symbol",
            "refresh",
        ])
        .output()
        .expect("run auto-init symbol refresh");
    assert!(
        ok_out.status.success(),
        "auto-init symbol refresh failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert!(project_dir.path().join("auto_init.circuit.yaml").exists());
    assert!(
        project_dir
            .path()
            .join("auto_init.symbols.kicad_sym")
            .exists()
    );

    let desc_out = netloom_bin()
        .args([
            "--circuit",
            ok_stem.to_str().unwrap(),
            "--output-format",
            "json",
            "describe",
        ])
        .output()
        .expect("run describe after auto-init");
    assert!(
        desc_out.status.success(),
        "describe failed after symbol refresh auto-init: {}",
        String::from_utf8_lossy(&desc_out.stdout)
    );
}
