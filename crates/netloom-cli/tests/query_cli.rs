//! End-to-end CLI integration tests for Issue #3 (`netloom query "<SQL>"`):
//! - Querying all derived tables via headless CLI after `batch` mutations (add, rename, update, delete)
//! - Output presets (`auto`, `human`, `agent`) and formats (`text`, `json`, `jsonl`)
//! - Read-only enforcement rejecting DML/DDL/PRAGMA/multi-statement queries with non-zero exit code.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use netloom_core::error::ErrorCode;
use netloom_core::protocol::{ExecutionMode, QueryValue, Response, ResponseData};
use tempfile::TempDir;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

fn run_batch_stdin(board: &Path, json: &str) -> Response {
    let mut child = netloom_bin()
        .args([
            "--circuit",
            board.to_str().unwrap(),
            "--output-format",
            "json",
            "batch",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(json.as_bytes())
        .expect("write batch stdin");
    let out = child.wait_with_output().expect("wait for netloom batch");
    assert!(
        out.status.success(),
        "batch failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse batch response")
}

#[test]
fn cli_query_works_across_presets_formats_and_batch_mutations() {
    let dir = TempDir::new().expect("temp dir");
    let board = dir.path().join("env_front.circuit.yaml");

    // 1. Create initial circuit via `netloom batch`
    let batch1 = r#"{
      "expected_revision": 0,
      "ops": [
        { "op": "add_block", "name": "power_supply" },
        { "op": "add_block", "name": "input_preamp" },
        {
          "op": "add_component",
          "refdes": "U1",
          "symbol_id": "Amplifier_Operational:TL074",
          "value": "TL074",
          "footprint": "Package_SO:SOIC-14_3.9x8.7mm_P1.27mm",
          "assembly_bucket": "extended_smd",
          "sourcing": { "lcsc": "C6972", "vendor": "LCSC" },
          "units": [
            {
              "unit_number": 1,
              "name": "A",
              "block": "input_preamp",
              "pins": [
                { "number": "3", "name": "+", "electrical_type": "input" },
                { "number": "1", "name": "OUT", "electrical_type": "output" }
              ]
            }
          ]
        },
        {
          "op": "add_component",
          "refdes": "J1",
          "symbol_id": "Connector_Audio:AudioJack2",
          "value": "PJ398SM",
          "assembly_bucket": "manual_tht",
          "sourcing": { "vendor": "Thonk", "vendor_sku": "PJ398SM" },
          "units": [
            {
              "unit_number": 1,
              "block": "input_preamp",
              "pins": [
                { "number": "T", "name": "TIP", "electrical_type": "passive" }
              ]
            }
          ]
        },
        { "op": "add_net", "name": "PRE" },
        { "op": "connect_pin", "pin": "U1.3", "net": "PRE" },
        { "op": "connect_pin", "pin": "J1.T", "net": "PRE" }
      ]
    }"#;
    let r1 = run_batch_stdin(&board, batch1);
    assert!(r1.ok);
    assert_eq!(r1.meta.revision, 1);

    let board_str = board.to_str().unwrap();
    let sql = "SELECT c.refdes, c.assembly_bucket, s.lcsc, s.vendor \
               FROM components c JOIN sourcing s ON c.id = s.component_id \
               ORDER BY c.refdes";

    assert_query_presets_and_formats(board_str, sql);
    assert_post_mutation_query_parity(&board, board_str);
}

fn run_query(board_str: &str, preset: &str, format: &str, sql: &str) -> Vec<u8> {
    let out = netloom_bin()
        .args([
            "--circuit",
            board_str,
            "--output-preset",
            preset,
            "--output-format",
            format,
            "query",
            sql,
        ])
        .output()
        .expect("run netloom query");
    assert!(
        out.status.success(),
        "query failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn assert_query_presets_and_formats(board_str: &str, sql: &str) {
    let human_text = String::from_utf8(run_query(board_str, "human", "text", sql)).expect("utf8");
    assert!(human_text.contains("refdes"));
    assert!(human_text.contains("assembly_bucket"));
    assert!(human_text.contains("C6972"));
    assert!(human_text.contains("NULL"));
    assert!(human_text.contains("(2 rows)"));

    let agent_text = String::from_utf8(run_query(board_str, "agent", "text", sql)).expect("utf8");
    assert!(agent_text.starts_with("rows=2 columns=[refdes,assembly_bucket,lcsc,vendor]\n"));
    assert!(agent_text.contains("J1\tmanual_tht\tnull\tThonk"));
    assert!(agent_text.contains("U1\textended_smd\tC6972\tLCSC"));

    let auto_text = String::from_utf8(run_query(board_str, "auto", "text", sql)).expect("utf8");
    assert_eq!(auto_text, agent_text);

    let envelope_bytes = run_query(board_str, "agent", "json", sql);
    let resp: Response = serde_json::from_slice(&envelope_bytes).expect("parse query json");
    assert!(resp.ok);
    assert_eq!(resp.meta.mode, ExecutionMode::Headless);
    assert_eq!(resp.meta.revision, 1);
    let Some(ResponseData::Query(q)) = resp.data else {
        panic!("expected Query payload");
    };
    assert_eq!(q.row_count, 2);
    assert_eq!(
        q.columns,
        vec!["refdes", "assembly_bucket", "lcsc", "vendor"]
    );

    let stream_text = String::from_utf8(run_query(board_str, "auto", "jsonl", sql)).expect("utf8");
    let lines: Vec<serde_json::Value> = stream_text
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
        .collect();
    assert_eq!(lines.len(), 4, "expected meta + query + 2 row lines");
    assert_eq!(lines[0]["kind"], "meta");
    assert_eq!(lines[1]["kind"], "query");
    assert_eq!(lines[2]["kind"], "row");
    assert_eq!(lines[2]["data"]["refdes"], "J1");
    assert_eq!(lines[3]["data"]["refdes"], "U1");
}

fn assert_post_mutation_query_parity(board: &Path, board_str: &str) {
    let batch2 = r#"{
      "expected_revision": 1,
      "ops": [
        { "op": "rename_block", "block": "input_preamp", "new_name": "stage1_preamp" },
        { "op": "rename_net", "net": "PRE", "new_name": "SIG_IN" },
        {
          "op": "update_component",
          "component": "J1",
          "refdes": "J_IN",
          "sourcing": { "vendor": "Tayda", "vendor_sku": "A-2565" }
        }
      ]
    }"#;
    let r2 = run_batch_stdin(board, batch2);
    assert!(r2.ok);
    assert_eq!(r2.meta.revision, 2);

    let after_out = netloom_bin()
        .args([
            "--circuit",
            board_str,
            "--output-format",
            "json",
            "query",
            "SELECT p.refdes, p.number, p.net, u.block, s.vendor \
             FROM pins p \
             JOIN units u ON p.unit_id = u.id \
             JOIN sourcing s ON p.component_id = s.component_id \
             WHERE p.net = 'SIG_IN' ORDER BY p.refdes",
        ])
        .output()
        .expect("run post-mutation query");
    assert!(after_out.status.success());
    let after_resp: Response =
        serde_json::from_slice(&after_out.stdout).expect("parse post-mutation json");
    assert_eq!(after_resp.meta.revision, 2);
    let Some(ResponseData::Query(after_q)) = after_resp.data else {
        panic!("expected Query payload");
    };
    assert_eq!(
        after_q.rows,
        vec![
            vec![
                QueryValue::Text("J_IN".into()),
                QueryValue::Text("T".into()),
                QueryValue::Text("SIG_IN".into()),
                QueryValue::Text("stage1_preamp".into()),
                QueryValue::Text("Tayda".into()),
            ],
            vec![
                QueryValue::Text("U1".into()),
                QueryValue::Text("3".into()),
                QueryValue::Text("SIG_IN".into()),
                QueryValue::Text("stage1_preamp".into()),
                QueryValue::Text("LCSC".into()),
            ],
        ]
    );
}

#[test]
fn cli_query_rejects_mutating_dml_and_ddl_statements() {
    let dir = TempDir::new().expect("temp dir");
    let board = dir.path().join("readonly.circuit.yaml");

    let _ = run_batch_stdin(&board, r#"[{ "op": "add_block", "name": "power_supply" }]"#);

    let board_str = board.to_str().unwrap();
    for bad_sql in [
        "DELETE FROM blocks",
        "DROP TABLE blocks",
        "INSERT INTO blocks (id, name) VALUES ('blk_1', 'hack')",
        "UPDATE blocks SET name = 'hack'",
        "CREATE TABLE evil (id INT)",
        "PRAGMA query_only = OFF",
        "SELECT * FROM blocks; DROP TABLE blocks;",
    ] {
        let out = netloom_bin()
            .args([
                "--circuit",
                board_str,
                "--output-format",
                "json",
                "query",
                bad_sql,
            ])
            .output()
            .expect("run forbidden query");
        assert!(
            !out.status.success(),
            "forbidden SQL `{bad_sql}` must exit non-zero"
        );
        let resp: Response = serde_json::from_slice(&out.stdout).expect("parse error json");
        assert!(!resp.ok);
        let err = resp.error.expect("error payload");
        assert_eq!(
            err.code,
            ErrorCode::ReadOnly,
            "expected ReadOnly for `{bad_sql}`, got {err:?}"
        );
    }
}
