//! Phase 1 verification gate (Issue #6): 35-part Envelope Follower U1 Front-End Slice
//! benchmark constructed and verified end-to-end via headless `netloom` CLI commands.
//!
//! Covers:
//! - `netloom symbol refresh` flattening stock KiCad 10 symbol libraries (including
//!   `Amplifier_Operational:TL074` extending `LM2902` across 5 units / 14 pins)
//! - 100% offline circuit construction from scratch via staged `netloom batch` calls with
//!   `--expected-revision` optimistic concurrency (after deleting external KiCad libraries)
//! - Multi-unit `TL074` (`U1.1`–`U1.5`) distributed across 4 functional Blocks
//! - Externally driven Power Rails (`+12V`, `-12V`, `GND`), explicit No-Connect (`J2.TN`),
//!   all 4 Assembly Buckets (`basic_smd`, `extended_smd`, `manual_tht`, `dnp`), and
//!   multi-vendor sourcing metadata (LCSC + Tayda/Thonk/Mouser)
//! - `netloom check` exiting 0 with 0 ERC errors and 0 warnings
//! - `netloom describe` and `netloom query "<SQL>"` verifying counts, buckets, connectivity,
//!   and analog domain invariants (`C2` polarity, `D3` pinout, `J1.TN` vs `J2.TN`, `TP*` DNP)
//! - 100% offline lossless round-trip reloading of `<board>.circuit.yaml` +
//!   `<board>.symbols.kicad_sym` producing identical `Circuit`, SQLite projection, and ERC
//! - Verification of the committed canonical fixture under `fixtures/envelope-follower-u1/`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use netloom_core::erc::run_erc;
use netloom_core::model::{AssemblyBucket, PowerRail, Sourcing};
use netloom_core::persistence::CircuitStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    BatchOp, DescribeResult, ExecutionMode, QueryResult, QueryValue, Response, ResponseData,
    UnitSpec,
};
use serde_json::json;
use tempfile::TempDir;

const EXPECTED_BLOCKS: usize = 5;
const EXPECTED_COMPONENTS: usize = 35;
const EXPECTED_UNITS: usize = 39;
const EXPECTED_PINS: usize = 89;
const EXPECTED_CONNECTED_PINS: i64 = 88;
const EXPECTED_NO_CONNECT_PINS: i64 = 1;
const EXPECTED_NETS: usize = 23;
const EXPECTED_POWER_RAILS: usize = 3;
const EXPECTED_SYMBOLS: usize = 10;

const REQUIRED_SYMBOLS: &[&str] = &[
    "Amplifier_Operational:TL074",
    "Connector:TestPoint",
    "Connector_Audio:AudioJack2_SwitchT",
    "Connector_Generic:Conn_02x05_Odd_Even",
    "Device:C",
    "Device:C_Polarized",
    "Device:D_Schottky",
    "Device:R",
    "Device:R_Potentiometer",
    "Diode:BAT54S",
];

// ---------------------------------------------------------------------------
// KiCad 10 Source Symbol Libraries (deleted after `netloom symbol refresh`)
// ---------------------------------------------------------------------------

const AMPLIFIER_OPERATIONAL_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "LM2902"
		(pin_names (offset 0.127))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "U" (at 0 5.08 0) (effects (font (size 1.27 1.27))))
		(property "Value" "LM2902" (at 0 -5.08 0) (effects (font (size 1.27 1.27))))
		(property "Description" "Low-Power, Quad-Operational Amplifiers" (at 0 0 0) (effects (font (size 1.27 1.27))))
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
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "+" (effects (font (size 1.27 1.27)))) (number "5" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 -2.54 0) (length 2.54) (name "-" (effects (font (size 1.27 1.27)))) (number "6" (effects (font (size 1.27 1.27)))))
			(pin output line (at 7.62 0 180) (length 2.54) (name "" (effects (font (size 1.27 1.27)))) (number "7" (effects (font (size 1.27 1.27)))))
		)
		(symbol "LM2902_3_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin output line (at 7.62 0 180) (length 2.54) (name "" (effects (font (size 1.27 1.27)))) (number "8" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 -2.54 0) (length 2.54) (name "-" (effects (font (size 1.27 1.27)))) (number "9" (effects (font (size 1.27 1.27)))))
			(pin input line (at -7.62 2.54 0) (length 2.54) (name "+" (effects (font (size 1.27 1.27)))) (number "10" (effects (font (size 1.27 1.27)))))
		)
		(symbol "LM2902_4_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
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
		(property "Datasheet" "http://www.ti.com/lit/ds/symlink/tl071.pdf" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(property "Description" "Quad Low-Noise JFET-Input Operational Amplifiers" (at 0 0 0) (effects (font (size 1.27 1.27))))
	)
)"#;

const DEVICE_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "R"
		(pin_numbers hide)
		(pin_names (offset 0))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
		(property "Value" "R" (at 0 0 90) (effects (font (size 1.27 1.27))))
		(symbol "R_0_1"
			(rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none)))
		)
		(symbol "R_1_1"
			(pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 0 -3.81 90) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
		)
	)
	(symbol "C"
		(pin_numbers hide)
		(pin_names (offset 0.254))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "C" (at 0.635 2.54 0) (effects (font (size 1.27 1.27))))
		(property "Value" "C" (at 0.635 -2.54 0) (effects (font (size 1.27 1.27))))
		(symbol "C_0_1"
			(polyline (pts (xy -2.032 -0.762) (xy 2.032 -0.762)) (stroke (width 0.508) (type default)) (fill (type none)))
			(polyline (pts (xy -2.032 0.762) (xy 2.032 0.762)) (stroke (width 0.508) (type default)) (fill (type none)))
		)
		(symbol "C_1_1"
			(pin passive line (at 0 3.81 270) (length 2.794) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 0 -3.81 90) (length 2.794) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
		)
	)
	(symbol "C_Polarized"
		(pin_numbers hide)
		(pin_names (offset 0.254))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "C" (at 0.635 2.54 0) (effects (font (size 1.27 1.27))))
		(property "Value" "C_Polarized" (at 0.635 -2.54 0) (effects (font (size 1.27 1.27))))
		(symbol "C_Polarized_0_1"
			(rectangle (start -2.032 0.508) (end 2.032 1.016) (stroke (width 0) (type default)) (fill (type outline)))
			(polyline (pts (xy -2.032 -0.762) (xy 2.032 -0.762)) (stroke (width 0.508) (type default)) (fill (type none)))
		)
		(symbol "C_Polarized_1_1"
			(pin passive line (at 0 3.81 270) (length 2.794) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 0 -3.81 90) (length 2.794) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
		)
	)
	(symbol "D_Schottky"
		(pin_numbers hide)
		(pin_names (offset 1.016) hide)
		(in_bom yes)
		(on_board yes)
		(property "Reference" "D" (at 0 2.54 0) (effects (font (size 1.27 1.27))))
		(property "Value" "D_Schottky" (at 0 -2.54 0) (effects (font (size 1.27 1.27))))
		(symbol "D_Schottky_0_1"
			(polyline (pts (xy 1.27 1.27) (xy 1.27 -1.27) (xy -1.27 0) (xy 1.27 1.27)) (stroke (width 0.254) (type default)) (fill (type none)))
			(polyline (pts (xy -1.27 1.27) (xy -1.27 -1.27)) (stroke (width 0.254) (type default)) (fill (type none)))
		)
		(symbol "D_Schottky_1_1"
			(pin passive line (at -3.81 0 0) (length 2.54) (name "K" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 3.81 0 180) (length 2.54) (name "A" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
		)
	)
	(symbol "R_Potentiometer"
		(pin_names (offset 1.016) hide)
		(in_bom yes)
		(on_board yes)
		(property "Reference" "RV" (at -4.445 0 0) (effects (font (size 1.27 1.27))))
		(property "Value" "R_Potentiometer" (at -4.445 -2.54 0) (effects (font (size 1.27 1.27))))
		(symbol "R_Potentiometer_0_1"
			(rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none)))
		)
		(symbol "R_Potentiometer_1_1"
			(pin passive line (at 0 5.08 270) (length 2.54) (name "1" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 2.54 0 180) (length 1.524) (name "2" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 0 -5.08 90) (length 2.54) (name "3" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
		)
	)
)"#;

const DIODE_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "BAT54S"
		(pin_names (offset 1.016))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "D" (at 0 5.08 0) (effects (font (size 1.27 1.27))))
		(property "Value" "BAT54S" (at 0 -5.08 0) (effects (font (size 1.27 1.27))))
		(symbol "BAT54S_0_1"
			(rectangle (start -2.54 -2.54) (end 2.54 2.54) (stroke (width 0.254) (type default)) (fill (type background)))
		)
		(symbol "BAT54S_1_1"
			(pin passive line (at -5.08 1.27 0) (length 2.54) (name "A1" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at -5.08 -1.27 0) (length 2.54) (name "K2" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 5.08 0 180) (length 2.54) (name "K1/A2" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
		)
	)
)"#;

const CONNECTOR_GENERIC_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "Conn_02x05_Odd_Even"
		(pin_names (offset 1.016))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "J" (at 0 7.62 0) (effects (font (size 1.27 1.27))))
		(property "Value" "Conn_02x05_Odd_Even" (at 0 -7.62 0) (effects (font (size 1.27 1.27))))
		(symbol "Conn_02x05_Odd_Even_0_1"
			(rectangle (start -3.81 -6.35) (end 3.81 6.35) (stroke (width 0.254) (type default)) (fill (type background)))
		)
		(symbol "Conn_02x05_Odd_Even_1_1"
			(pin passive line (at -6.35 5.08 0) (length 2.54) (name "Pin_1" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 6.35 5.08 180) (length 2.54) (name "Pin_2" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
			(pin passive line (at -6.35 2.54 0) (length 2.54) (name "Pin_3" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 6.35 2.54 180) (length 2.54) (name "Pin_4" (effects (font (size 1.27 1.27)))) (number "4" (effects (font (size 1.27 1.27)))))
			(pin passive line (at -6.35 0 0) (length 2.54) (name "Pin_5" (effects (font (size 1.27 1.27)))) (number "5" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 6.35 0 180) (length 2.54) (name "Pin_6" (effects (font (size 1.27 1.27)))) (number "6" (effects (font (size 1.27 1.27)))))
			(pin passive line (at -6.35 -2.54 0) (length 2.54) (name "Pin_7" (effects (font (size 1.27 1.27)))) (number "7" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 6.35 -2.54 180) (length 2.54) (name "Pin_8" (effects (font (size 1.27 1.27)))) (number "8" (effects (font (size 1.27 1.27)))))
			(pin passive line (at -6.35 -5.08 0) (length 2.54) (name "Pin_9" (effects (font (size 1.27 1.27)))) (number "9" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 6.35 -5.08 180) (length 2.54) (name "Pin_10" (effects (font (size 1.27 1.27)))) (number "10" (effects (font (size 1.27 1.27)))))
		)
	)
)"#;

const CONNECTOR_AUDIO_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "AudioJack2_SwitchT"
		(pin_names (offset 1.016))
		(in_bom yes)
		(on_board yes)
		(property "Reference" "J" (at 0 5.08 0) (effects (font (size 1.27 1.27))))
		(property "Value" "AudioJack2_SwitchT" (at 0 -5.08 0) (effects (font (size 1.27 1.27))))
		(symbol "AudioJack2_SwitchT_0_1"
			(rectangle (start -2.54 -3.81) (end 2.54 3.81) (stroke (width 0.254) (type default)) (fill (type background)))
		)
		(symbol "AudioJack2_SwitchT_1_1"
			(pin passive line (at 5.08 2.54 180) (length 2.54) (name "T" (effects (font (size 1.27 1.27)))) (number "T" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 5.08 0 180) (length 2.54) (name "TN" (effects (font (size 1.27 1.27)))) (number "TN" (effects (font (size 1.27 1.27)))))
			(pin passive line (at 5.08 -2.54 180) (length 2.54) (name "S" (effects (font (size 1.27 1.27)))) (number "S" (effects (font (size 1.27 1.27)))))
		)
	)
)"#;

const CONNECTOR_SYM: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "TestPoint"
		(pin_numbers hide)
		(pin_names (offset 0.762) hide)
		(in_bom yes)
		(on_board yes)
		(property "Reference" "TP" (at 0 3.81 0) (effects (font (size 1.27 1.27))))
		(property "Value" "TestPoint" (at 0 -3.81 0) (effects (font (size 1.27 1.27))))
		(symbol "TestPoint_0_1"
			(circle (center 0 1.27) (radius 0.762) (stroke (width 0.254) (type default)) (fill (type none)))
		)
		(symbol "TestPoint_1_1"
			(pin passive line (at 0 -2.54 90) (length 3.048) (name "1" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
		)
	)
)"#;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn write_kicad_symbol_libraries(dir: &Path) {
    fs::create_dir_all(dir).expect("create kicad lib dir");
    let files = [
        ("Amplifier_Operational.kicad_sym", AMPLIFIER_OPERATIONAL_SYM),
        ("Device.kicad_sym", DEVICE_SYM),
        ("Diode.kicad_sym", DIODE_SYM),
        ("Connector_Generic.kicad_sym", CONNECTOR_GENERIC_SYM),
        ("Connector_Audio.kicad_sym", CONNECTOR_AUDIO_SYM),
        ("Connector.kicad_sym", CONNECTOR_SYM),
    ];
    for (name, content) in files {
        fs::write(dir.join(name), content).expect("write kicad library file");
    }
}

fn run_symbol_refresh(board_path: &Path, kicad_dir: &Path) {
    let mut cmd = netloom_bin();
    cmd.args([
        "--circuit",
        board_path.to_str().unwrap(),
        "--output-format",
        "json",
        "symbol",
        "refresh",
        "--kicad-lib-dir",
        kicad_dir.to_str().unwrap(),
    ]);
    for sym in REQUIRED_SYMBOLS {
        cmd.args(["--symbol", sym]);
    }
    let out = cmd.output().expect("run netloom symbol refresh");
    assert!(
        out.status.success(),
        "symbol refresh failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse symbol refresh JSON");
    assert!(resp.ok, "symbol refresh response not ok: {resp:?}");
    let Some(ResponseData::SymbolRefresh(report)) = resp.data else {
        panic!("expected SymbolRefresh payload");
    };
    assert_eq!(report.total_locked, EXPECTED_SYMBOLS);
    assert_eq!(report.refreshed.len(), EXPECTED_SYMBOLS);
}

fn run_batch(board_path: &Path, expected_revision: u64, ops: &[BatchOp]) -> u64 {
    let payload = serde_json::to_vec(&json!({
        "expected_revision": expected_revision,
        "ops": ops,
    }))
    .expect("serialize batch payload");

    let mut child = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--expected-revision",
            &expected_revision.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch");

    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(&payload)
        .expect("write batch stdin");

    let out = child.wait_with_output().expect("wait for netloom batch");
    assert!(
        out.status.success(),
        "batch (expected_revision={expected_revision}) failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse batch JSON");
    assert!(resp.ok, "batch not ok: {resp:?}");
    assert_eq!(resp.meta.mode, ExecutionMode::Headless);
    assert!(!resp.meta.dirty);
    let Some(ResponseData::Batch(result)) = resp.data else {
        panic!("expected Batch payload");
    };
    assert_eq!(result.applied_ops, ops.len());
    result.revision
}

fn run_query(board_path: &Path, sql: &str) -> QueryResult {
    let out = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-format",
            "json",
            "query",
            sql,
        ])
        .output()
        .expect("run netloom query");
    assert!(
        out.status.success(),
        "query failed ({sql}): stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse query JSON");
    assert!(resp.ok, "query response not ok: {resp:?}");
    let Some(ResponseData::Query(result)) = resp.data else {
        panic!("expected Query payload");
    };
    result
}

fn run_describe(board_path: &Path, search: Option<&str>) -> DescribeResult {
    let mut cmd = netloom_bin();
    cmd.args([
        "--circuit",
        board_path.to_str().unwrap(),
        "--output-format",
        "json",
        "describe",
    ]);
    if let Some(term) = search {
        cmd.args(["--search", term]);
    }
    let out = cmd.output().expect("run netloom describe");
    assert!(
        out.status.success(),
        "describe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse describe JSON");
    assert!(resp.ok, "describe response not ok: {resp:?}");
    let Some(ResponseData::Describe(result)) = resp.data else {
        panic!("expected Describe payload");
    };
    result
}

// ---------------------------------------------------------------------------
// Benchmark Circuit Definition (Blocks, Nets, 35 Components, 88 Wires + 1 NC)
// ---------------------------------------------------------------------------

fn blocks_and_nets_ops() -> Vec<BatchOp> {
    let mut ops = vec![
        BatchOp::AddBlock {
            name: "power_supply".into(),
            parent_block: None,
            description: Some(
                "Eurorack +/-12V shrouded header, Schottky polarity protection, RC filter & decoupling"
                    .into(),
            ),
        },
        BatchOp::AddBlock {
            name: "input_preamp".into(),
            parent_block: None,
            description: Some("AC-coupled Eurorack input attenuator and x2.00 preamp (U1A)".into()),
        },
        BatchOp::AddBlock {
            name: "precision_fwr".into(),
            parent_block: None,
            description: Some(
                "Precision full-wave rectifier (U1B HWR + BAT54S + U1C unity summing amp)".into(),
            ),
        },
        BatchOp::AddBlock {
            name: "rect_output".into(),
            parent_block: None,
            description: Some("U1D unity-gain output buffer, 1k protection resistor, RECT OUT jack".into()),
        },
        BatchOp::AddBlock {
            name: "test_points".into(),
            parent_block: None,
            description: Some("DNP bring-up test points (GND, +12V, -12V, PRE, RECT)".into()),
        },
        // 3 externally driven Power Rails
        BatchOp::AddNet {
            name: "+12V".into(),
            net_class: Some("Power".into()),
            power_rail: Some(PowerRail {
                drive: netloom_core::model::PowerRailDrive::External,
            }),
        },
        BatchOp::AddNet {
            name: "-12V".into(),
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
    ];

    // 4 power-protection nets + 7 preamp nets + 7 FWR nets + 2 output nets = 20 signal nets
    let signal_nets = [
        ("NET_PWR_POS_RAW", Some("Power")),
        ("NET_PWR_NEG_RAW", Some("Power")),
        ("NET_POS_PROT", Some("Power")),
        ("NET_NEG_PROT", Some("Power")),
        ("NET_IN_JACK", None),
        ("NET_IN_AC", None),
        ("NET_GAIN_WIPER", None),
        ("NET_U1A_POS", None),
        ("NET_U1A_INV", None),
        ("NET_U1A_CG", None),
        ("NET_PREAMP_OUT", None),
        ("NET_FF_MID", None),
        ("NET_U1B_INV", None),
        ("NET_U1B_OUT", None),
        ("NET_RECT_HALF", None),
        ("NET_RECT_SUM", None),
        ("NET_FWR_FB_MID", None),
        ("NET_RECT_OUT", None),
        ("NET_RECT_BUF", None),
        ("NET_RECT_OUT_JACK", None),
    ];

    for (name, net_class) in signal_nets {
        ops.push(BatchOp::AddNet {
            name: name.into(),
            net_class: net_class.map(str::to_owned),
            power_rail: None,
        });
    }

    ops
}

fn lcsc_sourcing(lcsc: &str, mpn: &str, manufacturer: &str, notes: &str) -> Sourcing {
    Sourcing {
        lcsc: Some(lcsc.into()),
        mpn: Some(mpn.into()),
        manufacturer: Some(manufacturer.into()),
        vendor: Some("LCSC".into()),
        vendor_sku: Some(lcsc.into()),
        product_url: Some(format!("https://www.lcsc.com/product-detail/{lcsc}.html")),
        datasheet_url: None,
        datasheet_path: None,
        notes: Some(notes.into()),
    }
}

fn tht_sourcing(
    mpn: &str,
    manufacturer: &str,
    vendor: &str,
    vendor_sku: &str,
    product_url: &str,
    notes: &str,
) -> Sourcing {
    Sourcing {
        lcsc: None,
        mpn: Some(mpn.into()),
        manufacturer: Some(manufacturer.into()),
        vendor: Some(vendor.into()),
        vendor_sku: Some(vendor_sku.into()),
        product_url: Some(product_url.into()),
        datasheet_url: None,
        datasheet_path: None,
        notes: Some(notes.into()),
    }
}

fn single_unit_component(
    refdes: &str,
    symbol_id: &str,
    value: &str,
    footprint: &str,
    assembly_bucket: AssemblyBucket,
    block: &str,
    sourcing: Sourcing,
) -> BatchOp {
    BatchOp::AddComponent {
        refdes: refdes.into(),
        symbol_id: symbol_id.into(),
        value: value.into(),
        footprint: Some(footprint.into()),
        assembly_bucket,
        sourcing,
        units: vec![UnitSpec {
            unit_number: 1,
            name: None,
            block: Some(block.into()),
            pins: Vec::new(),
        }],
    }
}

fn r_10k_01_pct(refdes: &str, block: &str) -> BatchOp {
    single_unit_component(
        refdes,
        "Device:R",
        "10k 0.1%",
        "Resistor_SMD:R_0603_1608Metric",
        AssemblyBucket::ExtendedSmd,
        block,
        lcsc_sourcing(
            "C95204",
            "RT0603BRD0710KL",
            "YAGEO",
            "Extended SKU 3/3; +/-0.1% +/-25ppm/C thin film",
        ),
    )
}

fn u1_tl074_component() -> BatchOp {
    BatchOp::AddComponent {
        refdes: "U1".into(),
        symbol_id: "Amplifier_Operational:TL074".into(),
        value: "TL074HIDR".into(),
        footprint: Some("Package_SO:SOIC-14_3.9x8.7mm_P1.27mm".into()),
        assembly_bucket: AssemblyBucket::ExtendedSmd,
        sourcing: lcsc_sourcing(
            "C2878713",
            "TL074HIDR",
            "Texas Instruments",
            "Extended SKU 1/3; Quad JFET-input op-amp, 5/5 units utilized",
        ),
        units: vec![
            UnitSpec {
                unit_number: 1,
                name: Some("A".into()),
                block: Some("input_preamp".into()),
                pins: Vec::new(),
            },
            UnitSpec {
                unit_number: 2,
                name: Some("B".into()),
                block: Some("precision_fwr".into()),
                pins: Vec::new(),
            },
            UnitSpec {
                unit_number: 3,
                name: Some("C".into()),
                block: Some("precision_fwr".into()),
                pins: Vec::new(),
            },
            UnitSpec {
                unit_number: 4,
                name: Some("D".into()),
                block: Some("rect_output".into()),
                pins: Vec::new(),
            },
            UnitSpec {
                unit_number: 5,
                name: Some("E".into()),
                block: Some("power_supply".into()),
                pins: Vec::new(),
            },
        ],
    }
}

fn power_supply_components() -> Vec<BatchOp> {
    let mut ops = vec![
        u1_tl074_component(),
        single_unit_component(
            "J_PWR",
            "Connector_Generic:Conn_02x05_Odd_Even",
            "EURORACK_PWR",
            "Connector_IDC:IDC-Header_2x05_P2.54mm_Vertical",
            AssemblyBucket::ManualTht,
            "power_supply",
            tht_sourcing(
                "IDC 2x5P 2.54mm Shrouded",
                "Tayda",
                "Tayda",
                "A-2939",
                "https://www.taydaelectronics.com/connectors-sockets/box-headers/10-pin-box-header-connector-2-54mm.html",
                "1-2=-12V, 3-8=GND, 9-10=+12V",
            ),
        ),
        single_unit_component(
            "D1",
            "Device:D_Schottky",
            "B5819W",
            "Diode_SMD:D_SOD-123",
            AssemblyBucket::BasicSmd,
            "power_supply",
            lcsc_sourcing(
                "C8598",
                "B5819W SL",
                "CJ",
                "1=K, 2=A; +12V reverse polarity",
            ),
        ),
        single_unit_component(
            "D2",
            "Device:D_Schottky",
            "B5819W",
            "Diode_SMD:D_SOD-123",
            AssemblyBucket::BasicSmd,
            "power_supply",
            lcsc_sourcing(
                "C8598",
                "B5819W SL",
                "CJ",
                "1=K, 2=A; -12V reverse polarity",
            ),
        ),
        single_unit_component(
            "R1",
            "Device:R",
            "10R",
            "Resistor_SMD:R_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "power_supply",
            lcsc_sourcing(
                "C22859",
                "0603WAF100JT5E",
                "UNI-ROYAL",
                "+12V rail RC filter resistor",
            ),
        ),
        single_unit_component(
            "R2",
            "Device:R",
            "10R",
            "Resistor_SMD:R_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "power_supply",
            lcsc_sourcing(
                "C22859",
                "0603WAF100JT5E",
                "UNI-ROYAL",
                "-12V rail RC filter resistor",
            ),
        ),
    ];
    ops.extend(power_supply_capacitors());
    ops
}

fn power_supply_capacitors() -> Vec<BatchOp> {
    vec![
        single_unit_component(
            "C1",
            "Device:C_Polarized",
            "47uF 35V",
            "Capacitor_THT:CP_Radial_D6.3mm_P2.50mm",
            AssemblyBucket::ManualTht,
            "power_supply",
            tht_sourcing(
                "A-7257",
                "Tayda",
                "Tayda",
                "A-7257",
                "https://www.taydaelectronics.com/47uf-35v-105c-radial-electrolytic-capacitor-6x11mm.html",
                "+12V bulk electrolytic (C1.1=+12V, C1.2=GND)",
            ),
        ),
        single_unit_component(
            "C2",
            "Device:C_Polarized",
            "47uF 35V",
            "Capacitor_THT:CP_Radial_D6.3mm_P2.50mm",
            AssemblyBucket::ManualTht,
            "power_supply",
            tht_sourcing(
                "A-7257",
                "Tayda",
                "Tayda",
                "A-7257",
                "https://www.taydaelectronics.com/47uf-35v-105c-radial-electrolytic-capacitor-6x11mm.html",
                "-12V bulk electrolytic (inverted: C2.1=GND, C2.2=-12V)",
            ),
        ),
        single_unit_component(
            "C3",
            "Device:C",
            "100nF",
            "Capacitor_SMD:C_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "power_supply",
            lcsc_sourcing(
                "C14663",
                "CC0603KRX7R9BB104",
                "YAGEO",
                "50V X7R U1 +12V local decoupling",
            ),
        ),
        single_unit_component(
            "C4",
            "Device:C",
            "100nF",
            "Capacitor_SMD:C_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "power_supply",
            lcsc_sourcing(
                "C14663",
                "CC0603KRX7R9BB104",
                "YAGEO",
                "50V X7R U1 -12V local decoupling",
            ),
        ),
    ]
}

fn input_preamp_components() -> Vec<BatchOp> {
    let mut ops = vec![
        single_unit_component(
            "J1",
            "Connector_Audio:AudioJack2_SwitchT",
            "IN",
            "Connector_Audio:Jack_3.5mm_QingPu_WQP-PJ398SM_Vertical_CircularHoles",
            AssemblyBucket::ManualTht,
            "input_preamp",
            tht_sourcing(
                "WQP-PJ398SM",
                "QingPu",
                "Thonk",
                "PJ398SM",
                "https://www.thonk.co.uk/shop/3-5mm-jacks/",
                "Switched 3.5mm Thonkiconn input normaled to GND",
            ),
        ),
        single_unit_component(
            "RV1",
            "Device:R_Potentiometer",
            "A100K",
            "Potentiometer_THT:Potentiometer_Alpha_RD901F-40-00D_Single_Vertical",
            AssemblyBucket::ManualTht,
            "input_preamp",
            tht_sourcing(
                "RD901F-40-15R1-A100K",
                "Alpha",
                "Tayda",
                "A-1855",
                "https://www.taydaelectronics.com/100k-ohm-logarithmic-taper-potentiometer-round-knurled-plastic-shaft-pcb-9mm.html",
                "Audio-taper input attenuator (.1 CCW=GND, .2 wiper, .3 CW=in)",
            ),
        ),
        single_unit_component(
            "C7",
            "Device:C",
            "470nF",
            "Capacitor_THT:C_Rect_L7.2mm_W4.5mm_P5.00mm_FKS2_FKP2_MKS2_MKP2",
            AssemblyBucket::ManualTht,
            "input_preamp",
            tht_sourcing(
                "MKS2C034701C00KSSD",
                "WIMA",
                "Mouser",
                "505-MKS2C034701CKS",
                "https://www.mouser.com/ProductDetail/WIMA/MKS2C034701C00KSSD",
                "5mm box film AC coupling (fc = 3.72 Hz)",
            ),
        ),
    ];
    ops.extend(input_preamp_smd_components());
    ops
}

fn input_preamp_smd_components() -> Vec<BatchOp> {
    vec![
        single_unit_component(
            "C8",
            "Device:C",
            "33pF",
            "Capacitor_SMD:C_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "input_preamp",
            lcsc_sourcing(
                "C1663",
                "CL10C330JB8NNNC",
                "Samsung",
                "50V C0G U1A feedback stabilization",
            ),
        ),
        single_unit_component(
            "C9",
            "Device:C",
            "10uF",
            "Capacitor_SMD:C_1206_3216Metric",
            AssemblyBucket::BasicSmd,
            "input_preamp",
            lcsc_sourcing(
                "C13585",
                "CL31A106KBHNNNE",
                "Samsung",
                "50V X5R 1206 AC gain-ground cap",
            ),
        ),
        single_unit_component(
            "R3",
            "Device:R",
            "1M",
            "Resistor_SMD:R_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "input_preamp",
            lcsc_sourcing(
                "C22935",
                "0603WAF1004T5E",
                "UNI-ROYAL",
                "J1 jack anti-pop bleed",
            ),
        ),
        r_10k_01_pct("R4", "input_preamp"),
        single_unit_component(
            "R5",
            "Device:R",
            "1M",
            "Resistor_SMD:R_0603_1608Metric",
            AssemblyBucket::BasicSmd,
            "input_preamp",
            lcsc_sourcing(
                "C22935",
                "0603WAF1004T5E",
                "UNI-ROYAL",
                "U1A.+ wiper-lift safety",
            ),
        ),
        r_10k_01_pct("R6", "input_preamp"),
        r_10k_01_pct("R7", "input_preamp"),
    ]
}

fn fwr_output_and_tp_components() -> Vec<BatchOp> {
    let mut ops = vec![single_unit_component(
        "D3",
        "Diode:BAT54S",
        "BAT54S",
        "Package_TO_SOT_SMD:SOT-23",
        AssemblyBucket::ExtendedSmd,
        "precision_fwr",
        lcsc_sourcing(
            "C83935",
            "BAT54S",
            "ST(Semtech)",
            "Extended SKU 2/3; Pin1=A1, Pin2=K2, Pin3=K1/A2",
        ),
    )];

    for refdes in ["R8", "R9", "R10", "R11", "R12", "R13", "R14"] {
        ops.push(r_10k_01_pct(refdes, "precision_fwr"));
    }

    // rect_output (2 components: R15, J2)
    ops.push(single_unit_component(
        "R15",
        "Device:R",
        "1k",
        "Resistor_SMD:R_0603_1608Metric",
        AssemblyBucket::BasicSmd,
        "rect_output",
        lcsc_sourcing(
            "C21190",
            "0603WAF1001T5E",
            "UNI-ROYAL",
            "RECT OUT 1k output protection",
        ),
    ));
    ops.push(single_unit_component(
        "J2",
        "Connector_Audio:AudioJack2_SwitchT",
        "RECT OUT",
        "Connector_Audio:Jack_3.5mm_QingPu_WQP-PJ398SM_Vertical_CircularHoles",
        AssemblyBucket::ManualTht,
        "rect_output",
        tht_sourcing(
            "WQP-PJ398SM",
            "QingPu",
            "Thonk",
            "PJ398SM",
            "https://www.thonk.co.uk/shop/3-5mm-jacks/",
            "Rectifier output jack; TN pin explicitly marked No-Connect",
        ),
    ));

    // test_points (5 DNP components: TP1..TP5)
    for (refdes, value) in [
        ("TP1", "GND"),
        ("TP2", "+12V"),
        ("TP3", "-12V"),
        ("TP4", "PRE"),
        ("TP5", "RECT"),
    ] {
        ops.push(single_unit_component(
            refdes,
            "Connector:TestPoint",
            value,
            "TestPoint:TestPoint_Keystone_5000-5004_Miniature",
            AssemblyBucket::Dnp,
            "test_points",
            lcsc_sourcing(
                "C5199801",
                "RH-5001",
                "Ronghe",
                "DNP B.Cu bring-up test point",
            ),
        ));
    }

    ops
}

fn wiring_and_no_connect_ops() -> Vec<BatchOp> {
    let connections: &[(&str, &[&str])] = &[
        // Power supply & rails
        ("NET_PWR_POS_RAW", &["J_PWR.9", "J_PWR.10", "D1.2"]),
        ("NET_PWR_NEG_RAW", &["J_PWR.1", "J_PWR.2", "D2.1"]),
        ("NET_POS_PROT", &["D1.1", "R1.1"]),
        ("NET_NEG_PROT", &["D2.2", "R2.1"]),
        ("+12V", &["R1.2", "C1.1", "C3.1", "U1.4", "TP2.1"]),
        ("-12V", &["R2.2", "C2.2", "C4.1", "U1.11", "TP3.1"]),
        (
            "GND",
            &[
                "J_PWR.3", "J_PWR.4", "J_PWR.5", "J_PWR.6", "J_PWR.7", "J_PWR.8", "C1.2", "C2.1",
                "C3.2", "C4.2", "J1.S", "J1.TN", "R3.2", "RV1.1", "R5.2", "C9.2", "U1.5", "U1.10",
                "J2.S", "TP1.1",
            ],
        ),
        // input_preamp (U1A: pins 1, 2, 3)
        ("NET_IN_JACK", &["J1.T", "R3.1", "C7.1"]),
        ("NET_IN_AC", &["C7.2", "RV1.3"]),
        ("NET_GAIN_WIPER", &["RV1.2", "R4.1"]),
        ("NET_U1A_POS", &["R4.2", "R5.1", "U1.3"]),
        ("NET_U1A_INV", &["U1.2", "R6.1", "C8.1", "R7.1"]),
        ("NET_U1A_CG", &["R7.2", "C9.1"]),
        (
            "NET_PREAMP_OUT",
            &["U1.1", "R6.2", "C8.2", "R8.1", "R11.1", "TP4.1"],
        ),
        // precision_fwr (U1B: 5, 6, 7 + U1C: 8, 9, 10 + D3 BAT54S)
        ("NET_FF_MID", &["R11.2", "R12.1"]),
        ("NET_U1B_INV", &["R8.2", "U1.6", "R9.1", "D3.2"]),
        ("NET_U1B_OUT", &["U1.7", "D3.3"]),
        ("NET_RECT_HALF", &["D3.1", "R9.2", "R10.1"]),
        ("NET_RECT_SUM", &["R10.2", "R12.2", "U1.9", "R13.1"]),
        ("NET_FWR_FB_MID", &["R13.2", "R14.1"]),
        ("NET_RECT_OUT", &["U1.8", "R14.2", "U1.12", "TP5.1"]),
        // rect_output (U1D: 12, 13, 14 unity-gain buffer -> R15 -> J2)
        ("NET_RECT_BUF", &["U1.13", "U1.14", "R15.1"]),
        ("NET_RECT_OUT_JACK", &["R15.2", "J2.T"]),
    ];

    let mut ops = Vec::new();
    for (net, pins) in connections {
        for pin in *pins {
            ops.push(BatchOp::ConnectPin {
                pin: (*pin).into(),
                net: (*net).into(),
            });
        }
    }
    ops.push(BatchOp::SetPinNoConnect {
        pin: "J2.TN".into(),
    });
    ops
}

fn build_envelope_follower_u1_from_scratch(board_path: &Path) {
    // 1. Refresh flattened `<board>.symbols.kicad_sym` from KiCad 10 symbol libraries.
    let kicad_tmp = TempDir::new().expect("temp kicad lib dir");
    write_kicad_symbol_libraries(kicad_tmp.path());
    run_symbol_refresh(board_path, kicad_tmp.path());

    // Verify lockfile has zero `(extends ...)` before deleting external sources.
    let store = CircuitStore::new(board_path);
    let lockfile_text = store
        .load_symbols()
        .expect("load lockfile")
        .expect("lockfile must exist");
    assert!(
        !lockfile_text.contains("(extends"),
        "flattened lockfile must not contain `(extends ...)`"
    );

    // 2. Delete all external KiCad libraries to prove 100% offline construction.
    drop(kicad_tmp);

    // 3. Construct the 35-part Circuit via staged `netloom batch` calls with optimistic concurrency.
    let rev1 = run_batch(board_path, 0, &blocks_and_nets_ops());
    assert_eq!(rev1, 1);

    let mut components = power_supply_components();
    components.extend(input_preamp_components());
    components.extend(fwr_output_and_tp_components());
    assert_eq!(components.len(), EXPECTED_COMPONENTS);
    let rev2 = run_batch(board_path, rev1, &components);
    assert_eq!(rev2, 2);

    let rev3 = run_batch(board_path, rev2, &wiring_and_no_connect_ops());
    assert_eq!(rev3, 3);
}

// ---------------------------------------------------------------------------
// Verification Assertions (ERC, Describe, SQLite Queries, Offline Round-Trip)
// ---------------------------------------------------------------------------

fn assert_erc_passes_cleanly(board_path: &Path) {
    let check_json = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "check",
            "--diagnostic-format",
            "json",
        ])
        .output()
        .expect("run netloom check json");
    assert!(
        check_json.status.success(),
        "netloom check must exit 0: stdout={} stderr={}",
        String::from_utf8_lossy(&check_json.stdout),
        String::from_utf8_lossy(&check_json.stderr)
    );
    let resp: Response = serde_json::from_slice(&check_json.stdout).expect("parse check JSON");
    assert!(resp.ok);
    let Some(ResponseData::Check(report)) = resp.data else {
        panic!("expected Check payload");
    };
    assert!(
        report.passed && report.error_count == 0 && report.warning_count == 0,
        "expected 0 ERC errors and 0 warnings, got: {report:?}"
    );
    assert_eq!(report.waived_count, 0);
    assert_eq!(report.diagnostics, []);

    let check_compact = netloom_bin()
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "check",
            "--diagnostic-format",
            "compact",
        ])
        .output()
        .expect("run netloom check compact");
    assert!(check_compact.status.success());
    let compact_text = String::from_utf8_lossy(&check_compact.stdout);
    assert!(
        compact_text.contains("passed=true") && compact_text.contains("errors=0"),
        "unexpected compact check output: {compact_text}"
    );
}

fn assert_describe_counts_and_search(board_path: &Path) {
    let desc = run_describe(board_path, None);
    assert_eq!(desc.summary.blocks, EXPECTED_BLOCKS);
    assert_eq!(desc.summary.components, EXPECTED_COMPONENTS);
    assert_eq!(desc.summary.units, EXPECTED_UNITS);
    assert_eq!(desc.summary.pins, EXPECTED_PINS);
    assert_eq!(desc.summary.nets, EXPECTED_NETS);
    assert_eq!(desc.summary.power_rails, EXPECTED_POWER_RAILS);
    assert_eq!(desc.summary.erc_waivers, 0);
    assert_eq!(desc.summary.review_pins, 0);
    assert_eq!(desc.blocks.len(), EXPECTED_BLOCKS);
    assert_eq!(desc.components.len(), EXPECTED_COMPONENTS);
    assert_eq!(desc.nets.len(), EXPECTED_NETS);

    // Search filter finds multi-unit TL074 and its 5 units
    let tl074 = run_describe(board_path, Some("TL074"));
    assert_eq!(tl074.components.len(), 1);
    assert_eq!(tl074.components[0].refdes, "U1");
    assert_eq!(tl074.components[0].units.len(), 5);

    // Search filter finds manual_tht Thonk jacks
    let thonk = run_describe(board_path, Some("Thonk"));
    let refs: Vec<&str> = thonk.components.iter().map(|c| c.refdes.as_str()).collect();
    assert_eq!(refs, vec!["J1", "J2"]);
}

fn assert_sql_counts_and_connectivity(board_path: &Path) {
    // 1. Assembly Bucket breakdown
    let buckets = run_query(
        board_path,
        "SELECT assembly_bucket, COUNT(*) AS cnt FROM components GROUP BY assembly_bucket ORDER BY assembly_bucket",
    );
    assert_eq!(
        buckets.rows,
        vec![
            vec![
                QueryValue::Text("basic_smd".into()),
                QueryValue::Integer(11)
            ],
            vec![QueryValue::Text("dnp".into()), QueryValue::Integer(5)],
            vec![
                QueryValue::Text("extended_smd".into()),
                QueryValue::Integer(12)
            ],
            vec![
                QueryValue::Text("manual_tht".into()),
                QueryValue::Integer(7)
            ],
        ]
    );

    // 2. Pin state counts (88 connected, 1 no_connect, 0 floating)
    let pin_states = run_query(
        board_path,
        "SELECT state, COUNT(*) FROM pins GROUP BY state ORDER BY state",
    );
    assert_eq!(
        pin_states.rows,
        vec![
            vec![
                QueryValue::Text("connected".into()),
                QueryValue::Integer(EXPECTED_CONNECTED_PINS),
            ],
            vec![
                QueryValue::Text("no_connect".into()),
                QueryValue::Integer(EXPECTED_NO_CONNECT_PINS),
            ],
        ]
    );

    // 3. Multi-unit TL074 (U1) distributed across 4 functional Blocks
    let u1_units = run_query(
        board_path,
        "SELECT unit_number, block FROM units WHERE refdes = 'U1' ORDER BY unit_number",
    );
    assert_eq!(
        u1_units.rows,
        vec![
            vec![
                QueryValue::Integer(1),
                QueryValue::Text("input_preamp".into())
            ],
            vec![
                QueryValue::Integer(2),
                QueryValue::Text("precision_fwr".into())
            ],
            vec![
                QueryValue::Integer(3),
                QueryValue::Text("precision_fwr".into())
            ],
            vec![
                QueryValue::Integer(4),
                QueryValue::Text("rect_output".into())
            ],
            vec![
                QueryValue::Integer(5),
                QueryValue::Text("power_supply".into())
            ],
        ]
    );

    // 4. Externally driven Power Rails
    let rails = run_query(
        board_path,
        "SELECT name, power_rail_drive FROM nets WHERE power_rail_drive IS NOT NULL ORDER BY name",
    );
    assert_eq!(
        rails.rows,
        vec![
            vec![
                QueryValue::Text("+12V".into()),
                QueryValue::Text("external".into()),
            ],
            vec![
                QueryValue::Text("-12V".into()),
                QueryValue::Text("external".into()),
            ],
            vec![
                QueryValue::Text("GND".into()),
                QueryValue::Text("external".into()),
            ],
        ]
    );

    assert_sql_domain_invariants(board_path);
}

fn assert_sql_domain_invariants(board_path: &Path) {
    // 5. Domain invariants: C2 inverted negative-rail polarity, D3 BAT54S SOT-23 pinout,
    //    J1.TN normalled to GND vs J2.TN No-Connect, and U1 power rails
    let key_pins = run_query(
        board_path,
        "SELECT refdes || '.' || number AS pin, state, COALESCE(net, '') AS net \
         FROM pins \
         WHERE (refdes = 'C2') \
            OR (refdes = 'D3') \
            OR (refdes IN ('J1', 'J2') AND number = 'TN') \
            OR (refdes = 'U1' AND number IN ('4', '11')) \
         ORDER BY refdes, number",
    );
    assert_eq!(
        key_pins.rows,
        vec![
            vec![
                QueryValue::Text("C2.1".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("GND".into()),
            ],
            vec![
                QueryValue::Text("C2.2".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("-12V".into()),
            ],
            vec![
                QueryValue::Text("D3.1".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("NET_RECT_HALF".into()),
            ],
            vec![
                QueryValue::Text("D3.2".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("NET_U1B_INV".into()),
            ],
            vec![
                QueryValue::Text("D3.3".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("NET_U1B_OUT".into()),
            ],
            vec![
                QueryValue::Text("J1.TN".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("GND".into()),
            ],
            vec![
                QueryValue::Text("J2.TN".into()),
                QueryValue::Text("no_connect".into()),
                QueryValue::Text(String::new()),
            ],
            vec![
                QueryValue::Text("U1.11".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("-12V".into()),
            ],
            vec![
                QueryValue::Text("U1.4".into()),
                QueryValue::Text("connected".into()),
                QueryValue::Text("+12V".into()),
            ],
        ]
    );

    // 6. Sourcing completeness: 23 SMD parts have LCSC + footprint; 7 manual_tht have vendor + MPN;
    //    5 DNP test points use C5199801
    let sourcing_audit = run_query(
        board_path,
        "SELECT \
           SUM(CASE WHEN c.assembly_bucket IN ('basic_smd', 'extended_smd') \
                     AND s.lcsc IS NOT NULL AND c.footprint IS NOT NULL THEN 1 ELSE 0 END), \
           SUM(CASE WHEN c.assembly_bucket = 'manual_tht' \
                     AND s.vendor IS NOT NULL AND s.mpn IS NOT NULL THEN 1 ELSE 0 END), \
           SUM(CASE WHEN c.assembly_bucket = 'dnp' AND s.lcsc = 'C5199801' THEN 1 ELSE 0 END) \
         FROM components c JOIN sourcing s ON s.component_id = c.id",
    );
    assert_eq!(
        sourcing_audit.rows,
        vec![vec![
            QueryValue::Integer(23),
            QueryValue::Integer(7),
            QueryValue::Integer(5),
        ]]
    );
}

fn assert_offline_lossless_roundtrip(board_path: &Path) {
    let store = CircuitStore::new(board_path);

    let circuit_a = store.load_circuit().expect("load circuit from disk");
    let symbols_a = store
        .load_symbol_library()
        .expect("load symbol lockfile from disk");
    let symbols_raw_a = store
        .load_symbols()
        .expect("read raw symbol lockfile")
        .expect("symbol lockfile must exist");

    assert_eq!(symbols_a.symbols.len(), EXPECTED_SYMBOLS);
    assert!(!symbols_raw_a.contains("(extends"));

    // Re-save into an isolated temp directory with zero external library paths and reload.
    let roundtrip_dir = TempDir::new().expect("roundtrip temp dir");
    let roundtrip_board = roundtrip_dir
        .path()
        .join("envelope_follower_u1.circuit.yaml");
    let roundtrip_store = CircuitStore::new(&roundtrip_board);
    roundtrip_store
        .save_circuit(&circuit_a)
        .expect("save circuit roundtrip");
    roundtrip_store
        .save_symbol_library(&symbols_a)
        .expect("save symbol lockfile roundtrip");

    let circuit_b = roundtrip_store
        .load_circuit()
        .expect("reload circuit offline");
    let symbols_b = roundtrip_store
        .load_symbol_library()
        .expect("reload symbol lockfile offline");
    let symbols_raw_b = roundtrip_store
        .load_symbols()
        .expect("read reloaded symbol lockfile")
        .expect("reloaded lockfile must exist");

    // 1. Identical Circuit struct and byte-identical Symbol Definition lockfile.
    assert_eq!(circuit_a, circuit_b);
    assert_eq!(symbols_a, symbols_b);
    assert_eq!(symbols_raw_a, symbols_raw_b);

    // 2. Identical :memory: SQLite projection across all key tables.
    let proj_a = CircuitProjection::from_circuit(&circuit_a).expect("projection A");
    let proj_b = CircuitProjection::from_circuit(&circuit_b).expect("projection B");
    for sql in [
        "SELECT name, parent_block, description FROM blocks ORDER BY name",
        "SELECT refdes, symbol_id, value, footprint, assembly_bucket FROM components ORDER BY refdes",
        "SELECT refdes, unit_number, name, block FROM units ORDER BY refdes, unit_number",
        "SELECT refdes, unit_number, number, name, electrical_type, state, net FROM pins ORDER BY refdes, number",
        "SELECT name, net_class, power_rail_drive FROM nets ORDER BY name",
        "SELECT refdes, lcsc, mpn, manufacturer, vendor, vendor_sku FROM sourcing ORDER BY refdes",
    ] {
        assert_eq!(
            proj_a.query(sql).expect("query A"),
            proj_b.query(sql).expect("query B"),
            "SQLite projection diverged on query: {sql}"
        );
    }

    // 3. Identical deterministic ERC report.
    let erc_a = run_erc(&circuit_a);
    let erc_b = run_erc(&circuit_b);
    assert_eq!(erc_a, erc_b);
    assert!(erc_b.passed);
    assert_eq!(erc_b.error_count, 0);
    assert_eq!(erc_b.warning_count, 0);

    // 4. Offline idempotent `netloom symbol refresh` with no external paths preserves lockfile bytes.
    let offline_refresh = netloom_bin()
        .args([
            "--circuit",
            roundtrip_board.to_str().unwrap(),
            "--output-format",
            "json",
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
    let symbols_raw_after = roundtrip_store
        .load_symbols()
        .expect("read post-refresh lockfile")
        .expect("post-refresh lockfile must exist");
    assert_eq!(symbols_raw_a, symbols_raw_after);
}

#[test]
fn phase1_gate_constructs_35_part_envelope_follower_u1_from_scratch() {
    let dir = TempDir::new().expect("temp board dir");
    let board_path = dir.path().join("envelope_follower_u1.circuit.yaml");

    build_envelope_follower_u1_from_scratch(&board_path);
    assert_erc_passes_cleanly(&board_path);
    assert_describe_counts_and_search(&board_path);
    assert_sql_counts_and_connectivity(&board_path);
    assert_offline_lossless_roundtrip(&board_path);
}

#[test]
fn phase1_gate_committed_fixture_matches_benchmark_and_roundtrips_offline() {
    let fixture_dir = workspace_root()
        .join("fixtures")
        .join("envelope-follower-u1");
    let src_circuit = fixture_dir.join("envelope_follower_u1.circuit.yaml");
    let src_symbols = fixture_dir.join("envelope_follower_u1.symbols.kicad_sym");

    assert!(
        src_circuit.is_file(),
        "missing canonical fixture: {}",
        src_circuit.display()
    );
    assert!(
        src_symbols.is_file(),
        "missing canonical symbol lockfile: {}",
        src_symbols.display()
    );

    // Copy into a TempDir so CLI lock files never dirty the git workspace.
    let work_dir = TempDir::new().expect("temp fixture work dir");
    let work_circuit = work_dir.path().join("envelope_follower_u1.circuit.yaml");
    let work_symbols = work_dir
        .path()
        .join("envelope_follower_u1.symbols.kicad_sym");
    fs::copy(&src_circuit, &work_circuit).expect("copy fixture circuit.yaml");
    fs::copy(&src_symbols, &work_symbols).expect("copy fixture symbols.kicad_sym");

    assert_erc_passes_cleanly(&work_circuit);
    assert_describe_counts_and_search(&work_circuit);
    assert_sql_counts_and_connectivity(&work_circuit);
    assert_offline_lossless_roundtrip(&work_circuit);

    // Verify the committed fixture matches a freshly constructed benchmark in topology & lockfile.
    let fresh_dir = TempDir::new().expect("fresh benchmark dir");
    let fresh_board = fresh_dir.path().join("envelope_follower_u1.circuit.yaml");
    build_envelope_follower_u1_from_scratch(&fresh_board);

    let fixture_sym_bytes = fs::read_to_string(&work_symbols).expect("read fixture symbols");
    let fresh_sym_bytes = fs::read_to_string(
        fresh_dir
            .path()
            .join("envelope_follower_u1.symbols.kicad_sym"),
    )
    .expect("read fresh symbols");
    assert_eq!(
        fixture_sym_bytes, fresh_sym_bytes,
        "committed symbol lockfile must match `netloom symbol refresh` output byte-for-byte"
    );

    let fixture_circuit = CircuitStore::new(&work_circuit)
        .load_circuit()
        .expect("load fixture circuit");
    let fresh_circuit = CircuitStore::new(&fresh_board)
        .load_circuit()
        .expect("load fresh circuit");
    let fixture_proj = CircuitProjection::from_circuit(&fixture_circuit).expect("fixture proj");
    let fresh_proj = CircuitProjection::from_circuit(&fresh_circuit).expect("fresh proj");

    for sql in [
        "SELECT name, parent_block, description FROM blocks ORDER BY name",
        "SELECT refdes, symbol_id, value, footprint, assembly_bucket FROM components ORDER BY refdes",
        "SELECT refdes, unit_number, name, block FROM units ORDER BY refdes, unit_number",
        "SELECT refdes, unit_number, number, name, electrical_type, state, net FROM pins ORDER BY refdes, number",
        "SELECT name, net_class, power_rail_drive FROM nets ORDER BY name",
        "SELECT refdes, lcsc, mpn, manufacturer, vendor, vendor_sku, product_url, notes FROM sourcing ORDER BY refdes",
    ] {
        assert_eq!(
            fixture_proj.query(sql).expect("fixture query"),
            fresh_proj.query(sql).expect("fresh query"),
            "committed fixture diverged from from-scratch benchmark on query: {sql}"
        );
    }
}

#[test]
#[ignore = "regenerates fixtures/envelope-follower-u1/ from scratch via netloom CLI"]
fn regenerate_committed_envelope_follower_u1_fixture() {
    let tmp = TempDir::new().expect("temp build dir");
    let tmp_board = tmp.path().join("envelope_follower_u1.circuit.yaml");
    build_envelope_follower_u1_from_scratch(&tmp_board);

    let fixture_dir = workspace_root()
        .join("fixtures")
        .join("envelope-follower-u1");
    fs::create_dir_all(&fixture_dir).expect("create fixtures/envelope-follower-u1");

    fs::copy(
        &tmp_board,
        fixture_dir.join("envelope_follower_u1.circuit.yaml"),
    )
    .expect("write fixture circuit.yaml");
    fs::copy(
        tmp.path().join("envelope_follower_u1.symbols.kicad_sym"),
        fixture_dir.join("envelope_follower_u1.symbols.kicad_sym"),
    )
    .expect("write fixture symbols.kicad_sym");
}
