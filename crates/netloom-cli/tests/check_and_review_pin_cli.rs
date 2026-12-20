//! End-to-end CLI integration tests for Issue #5:
//! - `netloom check [--diagnostic-format compact|json]` exit codes (0 on pass/waived, non-zero on error)
//!   and output formats (`text` in `human`/`agent` presets, `json`, `jsonl`)
//! - `netloom batch` with `add_erc_waiver` / `remove_erc_waiver`
//! - `netloom review-pin add|reply|resolve` across `human`/`agent` presets and `text`/`json`/`jsonl`
//! - Orphan preservation after deleting a target Component and reflection in `netloom query`.

use std::fs;
use std::process::Command;

use netloom_core::erc::ErcRule;
use netloom_core::protocol::{Response, ResponseData};
use tempfile::TempDir;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

fn failing_board_batch() -> &'static str {
    r#"{
      "ops": [
        { "op": "add_block", "name": "input_preamp" },
        { "op": "add_net", "name": "SIG" },
        { "op": "add_net", "name": "+5V", "net_class": "Power", "power_rail": { "drive": "internal" } },
        {
          "op": "add_component",
          "refdes": "R1",
          "symbol_id": "Device:R",
          "value": "10k",
          "footprint": "Resistor_SMD:R_0603_1608Metric",
          "assembly_bucket": "basic_smd",
          "sourcing": { "lcsc": "C25804" },
          "units": [
            {
              "unit_number": 1,
              "block": "input_preamp",
              "pins": [
                { "number": "1", "name": "~", "electrical_type": "passive" },
                { "number": "2", "name": "~", "electrical_type": "passive" }
              ]
            }
          ]
        },
        { "op": "connect_pin", "pin": "R1.1", "net": "SIG" }
      ]
    }"#
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn cli_check_exit_codes_diagnostic_formats_and_waiver_roundtrip() {
    let dir = TempDir::new().expect("temp dir");
    let board = dir.path().join("test_erc.circuit.yaml");
    let batch_file = dir.path().join("seed.json");
    fs::write(&batch_file, failing_board_batch()).expect("write seed");

    let seed = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "batch",
            "--file",
            batch_file.to_str().unwrap(),
        ])
        .output()
        .expect("run batch");
    assert!(seed.status.success(), "seed failed: {seed:?}");

    // 1. `netloom check --diagnostic-format json` exits non-zero when ERC fails,
    //    yet outputs a valid structured JSON Response with passed=false and 2 errors.
    let check_json = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "agent",
            "check",
            "--diagnostic-format",
            "json",
        ])
        .output()
        .expect("run check json");
    assert!(
        !check_json.status.success(),
        "expected non-zero exit on ERC failure"
    );
    let resp: Response =
        serde_json::from_slice(&check_json.stdout).expect("parse check JSON response");
    assert!(resp.ok);
    let Some(ResponseData::Check(report)) = resp.data else {
        panic!("expected Check data");
    };
    assert!(!report.passed);
    assert_eq!(report.error_count, 2);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::FloatingPin)
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::UndrivenPowerRail)
    );

    // 2. Compact human & agent text outputs + JSONL output.
    let check_human = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "human",
            "check",
            "--diagnostic-format",
            "compact",
        ])
        .output()
        .expect("run check human");
    assert!(!check_human.status.success());
    let human_stdout = String::from_utf8(check_human.stdout).unwrap();
    assert!(human_stdout.contains("ERC: FAILED"));
    assert!(human_stdout.contains("floating_pin"));
    assert!(human_stdout.contains("undriven_power_rail"));

    let check_agent = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "agent",
            "check",
        ])
        .output()
        .expect("run check agent");
    assert!(!check_agent.status.success());
    let agent_stdout = String::from_utf8(check_agent.stdout).unwrap();
    assert!(agent_stdout.contains("erc passed=false errors=2"));

    let check_jsonl = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "jsonl",
            "check",
        ])
        .output()
        .expect("run check jsonl");
    assert!(!check_jsonl.status.success());
    let jsonl_stdout = String::from_utf8(check_jsonl.stdout).unwrap();
    let lines: Vec<&str> = jsonl_stdout.lines().collect();
    assert_eq!(lines.len(), 4); // meta + check summary + 2 diagnostics

    // 3. Waive both diagnostics via `netloom batch` -> `netloom check` exits 0!
    let waiver_file = dir.path().join("waivers.json");
    fs::write(
        &waiver_file,
        r#"[
            {
              "op": "add_erc_waiver",
              "rule": "floating_pin",
              "target": "R1.2",
              "rationale": "Scope probe pad",
              "author": "brett"
            },
            {
              "op": "add_erc_waiver",
              "rule": "undriven_power_rail",
              "target": "+5V",
              "rationale": "External bench supply",
              "author": "brett"
            }
        ]"#,
    )
    .expect("write waivers");

    let apply_wvr = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "batch",
            "--file",
            waiver_file.to_str().unwrap(),
        ])
        .output()
        .expect("apply waivers");
    assert!(apply_wvr.status.success());

    let check_pass = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "agent",
            "check",
            "--diagnostic-format",
            "json",
        ])
        .output()
        .expect("run check after waiver");
    assert!(
        check_pass.status.success(),
        "expected exit 0 when all errors waived"
    );
    let pass_resp: Response = serde_json::from_slice(&check_pass.stdout).unwrap();
    let Some(ResponseData::Check(pass_report)) = pass_resp.data else {
        panic!("expected Check data");
    };
    assert!(pass_report.passed);
    assert_eq!(pass_report.error_count, 0);
    assert_eq!(pass_report.waived_count, 2);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn cli_review_pin_add_reply_resolve_orphan_and_sqlite_query() {
    let dir = TempDir::new().expect("temp dir");
    let board = dir.path().join("review_cli.circuit.yaml");
    let batch_file = dir.path().join("seed.json");
    fs::write(&batch_file, failing_board_batch()).expect("write seed");

    let seed = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "batch",
            "--file",
            batch_file.to_str().unwrap(),
        ])
        .output()
        .expect("run seed");
    assert!(seed.status.success());

    // 1. Add a Review Pin anchored to Component R1.
    let add = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "json",
            "review-pin",
            "add",
            "--target-kind",
            "component",
            "--target",
            "R1",
            "--author",
            "brett",
            "--owner",
            "agy",
            "--body",
            "Double-check resistor wattage",
        ])
        .output()
        .expect("run review-pin add");
    assert!(
        add.status.success(),
        "add failed: stdout={} stderr={}",
        String::from_utf8_lossy(&add.stdout),
        String::from_utf8_lossy(&add.stderr)
    );
    let add_resp: Response = serde_json::from_slice(&add.stdout).expect("parse add JSON");
    assert!(add_resp.ok);
    let Some(ResponseData::ReviewPin(rp)) = add_resp.data else {
        panic!("expected ReviewPin data");
    };
    let pin_id = rp.id.clone();
    assert!(pin_id.starts_with("rpn_"));
    assert!(!rp.resolved);
    assert!(!rp.orphaned);

    // 2. Reply in agent text mode.
    let reply = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "agent",
            "review-pin",
            "reply",
            &pin_id,
            "--author",
            "agy",
            "--body",
            "0603 is 100mW, plenty of headroom",
        ])
        .output()
        .expect("run review-pin reply");
    assert!(reply.status.success());
    let reply_stdout = String::from_utf8(reply.stdout).unwrap();
    assert!(reply_stdout.contains(&pin_id));
    assert!(reply_stdout.contains("messages=2"));

    // 3. Resolve in human text mode with a note.
    let resolve = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-preset",
            "human",
            "review-pin",
            "resolve",
            &pin_id,
            "--author",
            "brett",
            "--note",
            "Looks good!",
        ])
        .output()
        .expect("run review-pin resolve");
    assert!(resolve.status.success());
    let resolve_stdout = String::from_utf8(resolve.stdout).unwrap();
    assert!(resolve_stdout.contains("resolved"));
    assert!(resolve_stdout.contains("Looks good!"));

    // 4. Delete R1 via batch -> review pin survives as orphaned in `netloom query`.
    let del_file = dir.path().join("del_r1.json");
    fs::write(
        &del_file,
        r#"[{ "op": "remove_component", "component": "R1" }]"#,
    )
    .unwrap();
    let del = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "batch",
            "--file",
            del_file.to_str().unwrap(),
        ])
        .output()
        .expect("remove R1");
    assert!(del.status.success());

    let query = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "json",
            "query",
            "SELECT id, target_kind, orphaned, resolved, message_count FROM review_pins",
        ])
        .output()
        .expect("query review_pins");
    assert!(query.status.success());
    let q_resp: Response = serde_json::from_slice(&query.stdout).unwrap();
    let Some(ResponseData::Query(qr)) = q_resp.data else {
        panic!("expected Query data");
    };
    assert_eq!(qr.row_count, 1);
    assert_eq!(
        qr.rows[0],
        vec![
            netloom_core::protocol::QueryValue::Text(pin_id.clone()),
            netloom_core::protocol::QueryValue::Text("component".into()),
            netloom_core::protocol::QueryValue::Integer(1),
            netloom_core::protocol::QueryValue::Integer(1),
            netloom_core::protocol::QueryValue::Integer(3),
        ]
    );

    // 5. Reopen the orphaned review pin and add a circuit-wide review pin without --target.
    let reopen = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "json",
            "review-pin",
            "resolve",
            &pin_id,
            "--reopen",
        ])
        .output()
        .expect("reopen review pin");
    assert!(reopen.status.success());
    let reopen_resp: Response = serde_json::from_slice(&reopen.stdout).unwrap();
    let Some(ResponseData::ReviewPin(reopened)) = reopen_resp.data else {
        panic!("expected ReviewPin");
    };
    assert!(!reopened.resolved);
    assert!(reopened.orphaned);

    let circuit_pin = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "jsonl",
            "review-pin",
            "add",
            "--target-kind",
            "circuit",
            "--body",
            "Overall rev A signoff",
        ])
        .output()
        .expect("add circuit review pin");
    assert!(circuit_pin.status.success());
    let jsonl = String::from_utf8(circuit_pin.stdout).unwrap();
    assert!(jsonl.contains("\"kind\":\"review_pin\""));

    // 6. Missing --target for non-circuit target kind exits non-zero.
    let missing_target = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "review-pin",
            "add",
            "--target-kind",
            "net",
            "--body",
            "Missing net name",
        ])
        .output()
        .expect("missing target");
    assert!(!missing_target.status.success());
}
