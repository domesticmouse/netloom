//! End-to-end stdio JSON-RPC 2.0 integration tests for `netloom mcp`.
//!
//! Spawns the real `netloom mcp` binary over `stdin`/`stdout`/`stderr` pipes to verify:
//! - Strict `stdout` purity (every stdout line is a valid JSON-RPC 2.0 frame; all `tracing` logs go to `stderr`).
//! - `tools/list` schema completeness for all MCP tools (`inputSchema` and `outputSchema`).
//! - Headless round-trips for all MCP tools (including non-fatal `gui_not_running` on viewport tools
//!   and `isError: true` structured domain errors for `CONFLICT`, `NOT_FOUND`, `QUERY`, `VALIDATION`,
//!   and not-yet-implemented `export`).
//! - Live `AF_UNIX` IPC GUI round-trips (`mode: "ipc"`, `batch` + `save`, `viewport_state`,
//!   `viewport_focus`, `viewport_highlight` set/clear).

#![cfg(unix)]

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use netloom_core::engine::execute_with_projection;
use netloom_core::error::ErrorCode;
use netloom_core::ipc::{IPC_SOCKET_ENV, canonicalize_circuit_path};
use netloom_core::model::Circuit;
use netloom_core::persistence::CircuitStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, Request, ResolvedViewportTarget, Response, ResponseData,
    ResponseMeta, SaveResult, SelectedComponentInfo, ViewportCameraBounds, ViewportFocusResult,
    ViewportHighlightResult, ViewportStateResult, ViewportStatus, WireRequest,
};
use netloom_core::symbol::SymbolLibrary;
use netloom_core::viewport::{resolve_focus_target, resolve_highlight_targets};
use serde_json::{Value, json};
use tempfile::TempDir;

const EXPECTED_TOOLS: &[&str] = &[
    "init",
    "describe",
    "query",
    "check",
    "batch",
    "save",
    "export",
    "review_pin",
    "symbol_refresh",
    "parts_search",
    "parts_datasheet",
    "viewport_state",
    "viewport_focus",
    "viewport_highlight",
];

fn fixture_board_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml")
}

fn copy_u1_fixture_to(dir: &Path) -> PathBuf {
    let src_dir = fixture_board_path()
        .parent()
        .expect("fixture dir")
        .to_path_buf();
    for file_name in [
        "envelope_follower_u1.circuit.yaml",
        "envelope_follower_u1.symbols.kicad_sym",
        "envelope_follower_u1.layout.yaml",
    ] {
        let src = src_dir.join(file_name);
        if src.exists() {
            fs::copy(&src, dir.join(file_name)).expect("copy fixture file");
        }
    }
    dir.join("envelope_follower_u1.circuit.yaml")
}

/// Minimal stdio JSON-RPC 2.0 client harness driving a spawned `netloom mcp` child process.
struct McpStdioClient {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    stdout_frames: usize,
}

impl McpStdioClient {
    fn spawn(
        board_path: &Path,
        sock_path: &Path,
        extra_envs: &[(&str, &str)],
        extra_args: &[&str],
    ) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_netloom"));
        cmd.env(IPC_SOCKET_ENV, sock_path)
            .env("RUST_LOG", "info")
            .args(["--circuit", board_path.to_str().unwrap()])
            .args(extra_args)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn netloom mcp");
        let stdin = BufWriter::new(child.stdin.take().expect("child stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("child stdout"));
        Self {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
            stdout_frames: 0,
        }
    }

    fn send_frame(&mut self, msg: &Value) {
        let line = serde_json::to_string(msg).expect("serialize json-rpc frame");
        let stdin = self.stdin.as_mut().expect("stdin still open");
        stdin.write_all(line.as_bytes()).expect("write frame");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush stdin");
    }

    fn read_frame(&mut self) -> Value {
        let mut line = String::new();
        let bytes = self.stdout.read_line(&mut line).expect("read stdout line");
        assert!(bytes > 0, "netloom mcp closed stdout unexpectedly");
        let parsed: Value = serde_json::from_str(line.trim()).unwrap_or_else(|err| {
            panic!("stdout purity violation — non-JSON-RPC line emitted on stdout: {err}\nraw line: {line:?}")
        });
        assert_eq!(
            parsed.get("jsonrpc").and_then(Value::as_str),
            Some("2.0"),
            "every stdout frame must be JSON-RPC 2.0: {parsed}"
        );
        self.stdout_frames += 1;
        parsed
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "owned parameter matches callback/helper signature ergonomics"
    )]
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        let resp = self.read_frame();
        assert_eq!(
            resp.get("id").and_then(Value::as_u64),
            Some(id),
            "JSON-RPC response id mismatch: {resp}"
        );
        resp
    }

    fn initialize(&mut self) -> Value {
        let resp = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {
                    "name": "netloom-mcp-integration-test",
                    "version": "0.1.0"
                }
            }),
        );
        assert!(
            resp.get("error").is_none(),
            "initialize returned JSON-RPC error: {resp}"
        );
        self.send_frame(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }));
        resp["result"].clone()
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "owned parameter matches callback/helper signature ergonomics"
    )]
    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self.request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        );
        assert!(
            resp.get("error").is_none(),
            "tool '{name}' must return CallToolResult (not JSON-RPC transport error): {resp}"
        );
        resp["result"].clone()
    }

    fn close_and_collect_stderr(mut self) -> (std::process::ExitStatus, String) {
        // Closing stdin signals EOF to the stdio transport for a clean shutdown.
        drop(self.stdin.take());
        // Verify no trailing non-JSON-RPC garbage is emitted on stdout before EOF.
        let mut trailing = String::new();
        self.stdout
            .read_to_string(&mut trailing)
            .expect("drain stdout");
        assert!(
            trailing.trim().is_empty(),
            "unexpected trailing stdout bytes on shutdown: {trailing:?}"
        );
        let mut stderr_buf = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = stderr.read_to_string(&mut stderr_buf);
        }
        let status = self.child.wait().expect("wait for netloom mcp exit");
        (status, stderr_buf)
    }
}

/// Minimal mock HTTP server for offline `parts_search` and `parts_datasheet` testing.
struct MockPartsHttpServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockPartsHttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock parts HTTP");
        listener
            .set_nonblocking(true)
            .expect("set HTTP listener nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");
        let ds_url = format!("{base_url}/C6972.pdf");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        if first_line.starts_with("GET /C6972.pdf") {
                            let pdf = b"%PDF-1.4\n%mock-tl074-datasheet\n%%EOF\n";
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                pdf.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(pdf);
                        } else {
                            let body = json!({
                                "data": {
                                    "componentPageInfo": {
                                        "list": [
                                            {
                                                "componentCode": "C6972",
                                                "componentModelEn": "TL074CDR",
                                                "componentBrandEn": "Texas Instruments",
                                                "componentSpecificationEn": "SOIC-14",
                                                "componentLibraryType": "expand",
                                                "preferredComponentFlag": true,
                                                "stockCount": 12345,
                                                "componentPrices": [{ "productPrice": 0.42 }],
                                                "dataManualUrl": ds_url,
                                                "describe": "Quad JFET Op-Amp"
                                            }
                                        ]
                                    }
                                }
                            })
                            .to_string();
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body.as_bytes());
                        }
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockPartsHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct MockLiveGui {
    store: CircuitStore,
    canonical_circuit: PathBuf,
    circuit: Circuit,
    symbols: SymbolLibrary,
    projection: CircuitProjection,
    dirty: bool,
    highlighted: Vec<ResolvedViewportTarget>,
    camera: ViewportCameraBounds,
    fail_next_save: bool,
}

impl MockLiveGui {
    fn open(board_path: &Path) -> Self {
        let store = CircuitStore::new(board_path);
        let circuit = store.load_circuit().expect("load circuit");
        let symbols = store.load_symbol_library().expect("load symbols");
        let projection = CircuitProjection::from_circuit(&circuit).expect("init projection");
        Self {
            store,
            canonical_circuit: canonicalize_circuit_path(board_path).expect("canonicalize board"),
            circuit,
            symbols,
            projection,
            dirty: false,
            highlighted: Vec::new(),
            camera: ViewportCameraBounds {
                min_x: -20.0,
                min_y: -20.0,
                max_x: 220.0,
                max_y: 130.0,
                zoom: 6.0,
            },
            fail_next_save: false,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn handle(&mut self, wire: WireRequest) -> Response {
        let env = wire.into_envelope();
        let meta = ResponseMeta {
            mode: ExecutionMode::Ipc,
            revision: self.circuit.revision,
            dirty: self.dirty,
        };
        if let Some(target) = &env.circuit
            && canonicalize_circuit_path(target).ok().as_ref() != Some(&self.canonical_circuit)
        {
            return Response::failure_payload(
                meta,
                ErrorPayload {
                    code: ErrorCode::CircuitMismatch,
                    message: "different board open".to_owned(),
                    expected_revision: None,
                    actual_revision: None,
                },
            );
        }

        match env.request {
            Request::Save => {
                if self.fail_next_save {
                    self.fail_next_save = false;
                    return Response::failure_payload(
                        meta,
                        ErrorPayload {
                            code: ErrorCode::Io,
                            message: "simulated save I/O failure".to_owned(),
                            expected_revision: None,
                            actual_revision: None,
                        },
                    );
                }
                let mut saved_files = Vec::new();
                if self.dirty {
                    self.store
                        .save_circuit(&self.circuit)
                        .expect("save circuit");
                    self.dirty = false;
                    saved_files.push("envelope_follower_u1.circuit.yaml".to_owned());
                }
                let saved = !saved_files.is_empty();
                Response::success(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.revision,
                        dirty: self.dirty,
                    },
                    ResponseData::Save(SaveResult {
                        saved,
                        already_saved: !saved,
                        saved_files,
                    }),
                )
            }
            Request::ViewportState => {
                let selected_component =
                    self.circuit
                        .components
                        .first()
                        .map(|c| SelectedComponentInfo {
                            id: c.id.clone(),
                            refdes: c.refdes.clone(),
                            value: c.value.clone(),
                        });
                Response::success(
                    meta,
                    ResponseData::ViewportState(Box::new(ViewportStateResult {
                        status: ViewportStatus::Ok,
                        selected_component,
                        selected_units: Vec::new(),
                        selected_pin: None,
                        illuminated_net: None,
                        highlighted_targets: self.highlighted.clone(),
                        active_block: None,
                        active_drawer: None,
                        camera: Some(self.camera),
                        open_review_pin: None,
                    })),
                )
            }
            Request::ViewportFocus { target } => match resolve_focus_target(&self.circuit, &target)
            {
                Ok(resolved) => {
                    self.camera = ViewportCameraBounds {
                        min_x: 10.0,
                        min_y: 15.0,
                        max_x: 90.0,
                        max_y: 65.0,
                        zoom: 12.0,
                    };
                    Response::success(
                        meta,
                        ResponseData::ViewportFocus(ViewportFocusResult {
                            status: ViewportStatus::Ok,
                            target: Some(resolved),
                            camera: Some(self.camera),
                        }),
                    )
                }
                Err(err) => Response::failure(meta, &err),
            },
            Request::ViewportHighlight { targets, clear } => {
                if clear || targets.is_empty() {
                    self.highlighted.clear();
                    return Response::success(
                        meta,
                        ResponseData::ViewportHighlight(ViewportHighlightResult {
                            status: ViewportStatus::Ok,
                            cleared: true,
                            targets: Vec::new(),
                        }),
                    );
                }
                match resolve_highlight_targets(&self.circuit, &targets) {
                    Ok(resolved) => {
                        self.highlighted.clone_from(&resolved);
                        Response::success(
                            meta,
                            ResponseData::ViewportHighlight(ViewportHighlightResult {
                                status: ViewportStatus::Ok,
                                cleared: false,
                                targets: resolved,
                            }),
                        )
                    }
                    Err(err) => Response::failure(meta, &err),
                }
            }
            other => {
                let save_after = matches!(other, Request::Batch { save: true, .. });
                let is_mut = matches!(other, Request::Batch { .. } | Request::ReviewPin { .. });
                let mut resp = execute_with_projection(
                    &mut self.circuit,
                    &mut self.symbols,
                    &mut self.projection,
                    other,
                    ExecutionMode::Ipc,
                );
                if is_mut && resp.ok {
                    self.dirty = true;
                }
                if save_after && resp.ok {
                    if self.fail_next_save {
                        self.fail_next_save = false;
                        return Response::failure_payload(
                            ResponseMeta {
                                mode: ExecutionMode::Ipc,
                                revision: self.circuit.revision,
                                dirty: self.dirty,
                            },
                            ErrorPayload {
                                code: ErrorCode::Io,
                                message: format!(
                                    "batch applied in memory (rev {}), but saving to disk failed: simulated save I/O failure",
                                    self.circuit.revision
                                ),
                                expected_revision: None,
                                actual_revision: None,
                            },
                        );
                    }
                    self.store
                        .save_circuit(&self.circuit)
                        .expect("save circuit");
                    self.dirty = false;
                }
                resp.meta.dirty = self.dirty;
                resp
            }
        }
    }
}

struct MockIpcServer {
    sock_path: PathBuf,
    state: Arc<Mutex<MockLiveGui>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockIpcServer {
    fn start(board_path: &Path, sock_path: PathBuf) -> Self {
        let state = Arc::new(Mutex::new(MockLiveGui::open(board_path)));
        let state_bg = Arc::clone(&state);
        let listener = UnixListener::bind(&sock_path).expect("bind mock unix listener");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut reader = BufReader::new(&stream);
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) > 0 {
                            let wire: WireRequest =
                                serde_json::from_str(line.trim()).expect("valid WireRequest");
                            let resp = state_bg.lock().unwrap().handle(wire);
                            let mut out = serde_json::to_string(&resp).expect("serialize resp");
                            out.push('\n');
                            let mut writer = BufWriter::new(&stream);
                            let _ = writer.write_all(out.as_bytes());
                            let _ = writer.flush();
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            sock_path,
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn fail_next_save(&self) {
        self.state.lock().unwrap().fail_next_save = true;
    }
}

impl Drop for MockIpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn mcp_stdio_tools_list_stdout_purity_and_headless_roundtrips() {
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-mcp-hl-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let closed_sock = sock_dir.path().join("closed.sock");

    let board_dir = TempDir::new().expect("board temp dir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let datasheets_dir = board_dir.path().join("datasheets");

    let parts_http = MockPartsHttpServer::start();
    let jlcpcb_url = format!("{}/jlcpcb", parts_http.base_url);
    let jlcsearch_url = format!("{}/jlcsearch", parts_http.base_url);

    let mut client = McpStdioClient::spawn(
        &board_path,
        &closed_sock,
        &[
            ("NETLOOM_JLCPCB_API_URL", &jlcpcb_url),
            ("NETLOOM_JLCSEARCH_API_URL", &jlcsearch_url),
        ],
        &[],
    );

    // 1. Handshake & version parity with `netloom --version`
    let init = client.initialize();
    assert_eq!(init["serverInfo"]["name"], "netloom");
    let server_version = init["serverInfo"]["version"]
        .as_str()
        .expect("serverInfo.version");
    assert!(server_version.starts_with(env!("CARGO_PKG_VERSION")));
    let cli_version_out = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .arg("--version")
        .output()
        .expect("run netloom --version");
    assert!(cli_version_out.status.success());
    let cli_version = String::from_utf8_lossy(&cli_version_out.stdout);
    assert_eq!(format!("netloom {server_version}"), cli_version.trim());
    assert!(init["capabilities"]["tools"].is_object());

    // 2. tools/list schema completeness for all MCP tools
    let list_resp = client.request("tools/list", json!({}));
    assert!(list_resp.get("error").is_none());
    let tools = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(
        tools.len(),
        EXPECTED_TOOLS.len(),
        "must expose all expected MCP tools"
    );
    for expected in EXPECTED_TOOLS {
        let tool = tools
            .iter()
            .find(|t| t["name"] == *expected)
            .unwrap_or_else(|| panic!("missing tool '{expected}' in tools/list"));
        assert!(
            tool["description"].as_str().is_some_and(|d| !d.is_empty()),
            "tool '{expected}' missing description"
        );
        assert_eq!(
            tool["inputSchema"]["type"], "object",
            "tool '{expected}' inputSchema must be object"
        );
        assert!(
            tool["outputSchema"].is_object(),
            "tool '{expected}' missing outputSchema"
        );
    }

    // 3. describe (filtered)
    let desc = client.call_tool("describe", json!({ "search": "U1" }));
    assert_eq!(desc["isError"], false);
    assert_eq!(desc["structuredContent"]["ok"], true);
    assert_eq!(desc["structuredContent"]["meta"]["mode"], "headless");
    let base_rev = desc["structuredContent"]["meta"]["revision"]
        .as_u64()
        .expect("revision");
    assert!(desc["content"][0]["text"].as_str().unwrap().contains("U1"));

    // 4. query (valid SQL + syntax error -> isError: true)
    let q_ok = client.call_tool(
        "query",
        json!({ "sql": "SELECT refdes FROM components WHERE refdes = 'U1'" }),
    );
    assert_eq!(q_ok["isError"], false);
    assert_eq!(q_ok["structuredContent"]["data"]["row_count"], 1);

    let q_err = client.call_tool("query", json!({ "sql": "SELECT FROM ???" }));
    assert_eq!(q_err["isError"], true);
    assert_eq!(q_err["structuredContent"]["ok"], false);
    assert_eq!(q_err["structuredContent"]["error"]["code"], "QUERY");

    // 5. check (ERC)
    let chk = client.call_tool("check", json!({}));
    assert_eq!(chk["isError"], false);
    assert_eq!(chk["structuredContent"]["data"]["passed"], true);

    // 6. batch (happy path + expected_revision CONFLICT + unknown refdes NOT_FOUND)
    let batch_ok = client.call_tool(
        "batch",
        json!({
            "expected_revision": base_rev,
            "ops": [{ "op": "add_net", "name": "MCP_HL_NET" }]
        }),
    );
    assert_eq!(batch_ok["isError"], false);
    assert_eq!(
        batch_ok["structuredContent"]["meta"]["revision"],
        base_rev + 1
    );

    let batch_conflict = client.call_tool(
        "batch",
        json!({
            "expected_revision": base_rev,
            "ops": [{ "op": "add_net", "name": "CONFLICT_NET" }]
        }),
    );
    assert_eq!(batch_conflict["isError"], true);
    assert_eq!(
        batch_conflict["structuredContent"]["error"]["code"],
        "CONFLICT"
    );
    assert_eq!(
        batch_conflict["structuredContent"]["error"]["expected_revision"],
        base_rev
    );
    assert_eq!(
        batch_conflict["structuredContent"]["error"]["actual_revision"],
        base_rev + 1
    );

    let batch_not_found = client.call_tool(
        "batch",
        json!({
            "ops": [{ "op": "remove_component", "component": "NO_SUCH_REFDES" }]
        }),
    );
    assert_eq!(batch_not_found["isError"], true);
    assert_eq!(
        batch_not_found["structuredContent"]["error"]["code"],
        "NOT_FOUND"
    );

    // 7. save (headless no-op)
    let save_res = client.call_tool("save", json!({}));
    assert_eq!(save_res["isError"], false);
    assert_eq!(save_res["structuredContent"]["data"]["already_saved"], true);

    // 8. export (.net + .kicad_sch + BOM succeed cleanly)
    let export_dir = board_dir.path().join("mcp_exports");
    let exp_ok = client.call_tool(
        "export",
        json!({
            "net": true,
            "sch": true,
            "bom": true,
            "out_dir": export_dir.to_string_lossy()
        }),
    );
    assert_eq!(exp_ok["isError"], false);
    assert_eq!(exp_ok["structuredContent"]["ok"], true);
    assert_eq!(exp_ok["structuredContent"]["data"]["kind"], "export");
    assert_eq!(
        exp_ok["structuredContent"]["data"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(export_dir.join("envelope_follower_u1.net").exists());
    assert!(export_dir.join("envelope_follower_u1.kicad_sch").exists());
    assert!(
        export_dir
            .join("envelope_follower_u1_jlcpcb_bom.csv")
            .exists()
    );

    let sch_only_dir = board_dir.path().join("mcp_sch_only");
    let exp_sch = client.call_tool(
        "export",
        json!({
            "sch": true,
            "out_dir": sch_only_dir.to_string_lossy()
        }),
    );
    assert_eq!(exp_sch["isError"], false);
    assert_eq!(exp_sch["structuredContent"]["ok"], true);
    assert_eq!(exp_sch["structuredContent"]["data"]["schematic_units"], 39);
    assert_eq!(
        exp_sch["structuredContent"]["data"]["schematic_pwr_flags"],
        3
    );
    assert!(sch_only_dir.join("envelope_follower_u1.kicad_sch").exists());

    // 9. review_pin (add -> reply -> resolve)
    let rp_add = client.call_tool(
        "review_pin",
        json!({
            "action": "add",
            "target": { "kind": "component", "target": "U1" },
            "author": "agy",
            "body": "Check decoupling cap placement"
        }),
    );
    assert_eq!(rp_add["isError"], false);
    let pin_id = rp_add["structuredContent"]["data"]["id"]
        .as_str()
        .expect("review pin id")
        .to_owned();

    let rp_reply = client.call_tool(
        "review_pin",
        json!({
            "action": "reply",
            "id": pin_id,
            "author": "human",
            "body": "Placed within 3mm of pin 4"
        }),
    );
    assert_eq!(rp_reply["isError"], false);

    let rp_resolve = client.call_tool(
        "review_pin",
        json!({
            "action": "resolve",
            "id": pin_id,
            "resolved": true,
            "author": "agy",
            "note": "Verified"
        }),
    );
    assert_eq!(rp_resolve["isError"], false);
    assert_eq!(rp_resolve["structuredContent"]["data"]["resolved"], true);

    // 10. symbol_refresh (inline custom symbol)
    let sym_res = client.call_tool(
        "symbol_refresh",
        json!({
            "custom_symbols": [{
                "symbol_id": "Custom:MCP_TEST_PART",
                "reference_prefix": "J",
                "value": "MCP_TEST",
                "units": [{
                    "unit_number": 1,
                    "pins": [
                        { "number": "1", "name": "SIG", "electrical_type": "passive" },
                        { "number": "2", "name": "GND", "electrical_type": "passive" }
                    ]
                }]
            }]
        }),
    );
    assert_eq!(sym_res["isError"], false);
    assert!(
        sym_res["structuredContent"]["data"]["materialized_custom"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "Custom:MCP_TEST_PART")
    );

    // 10b. symbol_refresh with skip_malformed=true reports skipped malformed diagnostics
    let malformed_lib_dir = board_dir.path().join("malformed_libs");
    fs::create_dir_all(&malformed_lib_dir).unwrap();
    fs::write(
        malformed_lib_dir.join("Vendor.kicad_sym"),
        r#"(kicad_symbol_lib
  (version 20241209)
  (symbol "GoodPart"
    (property "Reference" "R" (at 0 0 0))
    (symbol "GoodPart_1_1" (pin passive line (at 0 0 0) (length 2.54) (name "1") (number "1")))
  )
  (symbol "BrokenPart" (property "Reference"))
)"#,
    )
    .unwrap();
    let partial_sym_res = client.call_tool(
        "symbol_refresh",
        json!({
            "kicad_lib_dirs": [malformed_lib_dir.to_str().unwrap()],
            "requested_symbols": ["Vendor:GoodPart"],
            "skip_malformed": true
        }),
    );
    assert_eq!(partial_sym_res["isError"], false);
    let diags = partial_sym_res["structuredContent"]["data"]["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0]["symbol_id"], "Vendor:BrokenPart");
    assert_eq!(diags[0]["kind"], "skipped_malformed");

    // 11. parts_search (mock HTTP)
    let parts_res = client.call_tool(
        "parts_search",
        json!({ "query": "TL074", "basic_only": false, "limit": 5 }),
    );
    assert_eq!(parts_res["isError"], false);
    assert_eq!(
        parts_res["structuredContent"]["data"]["matches"][0]["lcsc"],
        "C6972"
    );

    // 12. parts_datasheet (download + cache reuse + validation error)
    let ds_first = client.call_tool(
        "parts_datasheet",
        json!({
            "lcsc_id": "C6972",
            "out_dir": datasheets_dir.to_str().unwrap()
        }),
    );
    assert_eq!(ds_first["isError"], false);
    assert_eq!(ds_first["structuredContent"]["data"]["cached"], false);

    let ds_second = client.call_tool(
        "parts_datasheet",
        json!({
            "lcsc_id": "C6972",
            "out_dir": datasheets_dir.to_str().unwrap()
        }),
    );
    assert_eq!(ds_second["isError"], false);
    assert_eq!(ds_second["structuredContent"]["data"]["cached"], true);

    let ds_bad = client.call_tool(
        "parts_datasheet",
        json!({
            "lcsc_id": "INVALID",
            "out_dir": datasheets_dir.to_str().unwrap()
        }),
    );
    assert_eq!(ds_bad["isError"], true);
    assert_eq!(ds_bad["structuredContent"]["error"]["code"], "VALIDATION");

    // 13. viewport_state, viewport_focus, viewport_highlight -> non-fatal gui_not_running in headless mode
    for (tool, args) in [
        ("viewport_state", json!({})),
        ("viewport_focus", json!({ "target": "U1" })),
        (
            "viewport_highlight",
            json!({ "targets": ["U1", "NET_U1A_POS"], "clear": false }),
        ),
        ("viewport_highlight", json!({ "clear": true })),
    ] {
        let vp = client.call_tool(tool, args);
        assert_eq!(vp["isError"], false, "headless {tool} must be non-fatal");
        assert_eq!(vp["structuredContent"]["meta"]["mode"], "headless");
        assert_eq!(vp["structuredContent"]["data"]["status"], "gui_not_running");
    }

    // Close stdin and verify clean exit + tracing logs went strictly to stderr
    let (status, stderr) = client.close_and_collect_stderr();
    assert!(status.success(), "netloom mcp exited non-zero: {stderr}");
    assert!(
        stderr.contains("starting netloom stdio MCP server"),
        "expected tracing startup log on stderr, got: {stderr:?}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn mcp_stdio_live_af_unix_ipc_roundtrip() {
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-mcp-ipc-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let sock_path = sock_dir.path().join("ipc.sock");

    let board_dir = TempDir::new().expect("board temp dir");
    let board_path = copy_u1_fixture_to(board_dir.path());

    let server = MockIpcServer::start(&board_path, sock_path.clone());

    let mut client = McpStdioClient::spawn(&board_path, &sock_path, &[], &[]);
    let _ = client.initialize();

    // 1. describe over live IPC
    let desc = client.call_tool("describe", json!({}));
    assert_eq!(desc["isError"], false);
    assert_eq!(desc["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(desc["structuredContent"]["meta"]["dirty"], false);
    let base_rev = desc["structuredContent"]["meta"]["revision"]
        .as_u64()
        .expect("revision");

    // 2. batch without save -> mode=ipc, dirty=true
    let batch_res = client.call_tool(
        "batch",
        json!({
            "expected_revision": base_rev,
            "ops": [{ "op": "add_net", "name": "MCP_LIVE_NET" }],
            "save": false
        }),
    );
    assert_eq!(batch_res["isError"], false);
    assert_eq!(batch_res["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(batch_res["structuredContent"]["meta"]["dirty"], true);
    assert_eq!(
        batch_res["structuredContent"]["meta"]["revision"],
        base_rev + 1
    );

    // 3. query sees live unsaved net over IPC
    let q_res = client.call_tool(
        "query",
        json!({ "sql": "SELECT name FROM nets WHERE name = 'MCP_LIVE_NET'" }),
    );
    assert_eq!(q_res["isError"], false);
    assert_eq!(q_res["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(q_res["structuredContent"]["meta"]["dirty"], true);
    assert_eq!(q_res["structuredContent"]["data"]["row_count"], 1);

    // 4. save persists and clears dirty
    let save_res = client.call_tool("save", json!({}));
    assert_eq!(save_res["isError"], false);
    assert_eq!(save_res["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(save_res["structuredContent"]["meta"]["dirty"], false);
    assert_eq!(save_res["structuredContent"]["data"]["saved"], true);

    // 5. batch with save=true persists atomically and clears dirty
    let batch_save = client.call_tool(
        "batch",
        json!({
            "ops": [{ "op": "add_net", "name": "MCP_LIVE_SAVED_NET" }],
            "save": true
        }),
    );
    assert_eq!(batch_save["isError"], false);
    assert_eq!(batch_save["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(batch_save["structuredContent"]["meta"]["dirty"], false);

    // 6. batch with save=true propagates save failure cleanly as isError: true
    server.fail_next_save();
    let batch_save_err = client.call_tool(
        "batch",
        json!({
            "ops": [{ "op": "add_net", "name": "MCP_LIVE_SAVE_FAIL_NET" }],
            "save": true
        }),
    );
    assert_eq!(batch_save_err["isError"], true);
    assert_eq!(batch_save_err["structuredContent"]["error"]["code"], "IO");

    // 7. viewport_state over live IPC
    let vp_state = client.call_tool("viewport_state", json!({}));
    assert_eq!(vp_state["isError"], false);
    assert_eq!(vp_state["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(vp_state["structuredContent"]["data"]["status"], "ok");
    assert!(vp_state["structuredContent"]["data"]["camera"].is_object());

    // 8. viewport_focus over live IPC (valid + unknown target)
    let vp_focus = client.call_tool("viewport_focus", json!({ "target": "U1" }));
    assert_eq!(vp_focus["isError"], false);
    assert_eq!(vp_focus["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(vp_focus["structuredContent"]["data"]["status"], "ok");
    assert_eq!(
        vp_focus["structuredContent"]["data"]["target"]["label"],
        "U1"
    );
    assert_eq!(
        vp_focus["structuredContent"]["data"]["camera"]["zoom"],
        12.0
    );

    let vp_focus_err = client.call_tool("viewport_focus", json!({ "target": "DOES_NOT_EXIST" }));
    assert_eq!(vp_focus_err["isError"], true);
    assert_eq!(vp_focus_err["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(
        vp_focus_err["structuredContent"]["error"]["code"],
        "NOT_FOUND"
    );

    // 9. viewport_highlight set + clear over live IPC
    let vp_hl = client.call_tool(
        "viewport_highlight",
        json!({ "targets": ["U1", "NET_U1A_POS"], "clear": false }),
    );
    assert_eq!(vp_hl["isError"], false);
    assert_eq!(vp_hl["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(vp_hl["structuredContent"]["data"]["cleared"], false);
    assert_eq!(
        vp_hl["structuredContent"]["data"]["targets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let vp_clear = client.call_tool("viewport_highlight", json!({ "clear": true }));
    assert_eq!(vp_clear["isError"], false);
    assert_eq!(vp_clear["structuredContent"]["data"]["cleared"], true);

    let (status, stderr) = client.close_and_collect_stderr();
    assert!(status.success(), "netloom mcp exited non-zero: {stderr}");
}

fn custom_res_symbol_spec() -> Value {
    json!({
        "symbol_id": "Custom:TestRes",
        "reference_prefix": "R",
        "value": "10k",
        "units": [{
            "unit_number": 1,
            "pins": [
                { "number": "1", "name": "~", "electrical_type": "passive" },
                { "number": "2", "name": "~", "electrical_type": "passive" }
            ]
        }]
    })
}

#[test]
fn mcp_stdio_pure_mcp_init_and_symbol_refresh_auto_init_round_trips() {
    let tmp = TempDir::new().expect("tempdir");
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-mcp-init-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let closed_sock = sock_dir.path().join("no-gui.sock");
    let default_circuit = tmp.path().join("default.circuit.yaml");

    let mut client = McpStdioClient::spawn(&default_circuit, &closed_sock, &[], &["--headless"]);
    client.initialize();

    let custom_sym = custom_res_symbol_spec();

    // CUJ 1: init -> symbol_refresh -> describe
    let cuj1_stem = tmp.path().join("cuj1_board");
    let init_res = client.call_tool(
        "init",
        json!({ "circuit": cuj1_stem.display().to_string() }),
    );
    assert_eq!(init_res["isError"], false);
    assert_eq!(init_res["structuredContent"]["ok"], true);
    assert_eq!(init_res["structuredContent"]["data"]["name"], "cuj1_board");

    let refresh_res = client.call_tool(
        "symbol_refresh",
        json!({
            "circuit": cuj1_stem.display().to_string(),
            "custom_symbols": [custom_sym.clone()]
        }),
    );
    assert_eq!(refresh_res["isError"], false);

    let desc_res = client.call_tool(
        "describe",
        json!({ "circuit": cuj1_stem.display().to_string() }),
    );
    assert_eq!(desc_res["isError"], false);
    assert_eq!(desc_res["structuredContent"]["meta"]["revision"], 0);

    // CUJ 2: symbol_refresh before init on a new path auto-initializes .circuit.yaml
    let cuj2_stem = tmp.path().join("cuj2_auto");
    let auto_res = client.call_tool(
        "symbol_refresh",
        json!({
            "circuit": cuj2_stem.display().to_string(),
            "custom_symbols": [custom_sym]
        }),
    );
    assert_eq!(auto_res["isError"], false);
    assert!(tmp.path().join("cuj2_auto.circuit.yaml").exists());
    assert!(tmp.path().join("cuj2_auto.symbols.kicad_sym").exists());

    let auto_desc = client.call_tool(
        "describe",
        json!({ "circuit": cuj2_stem.display().to_string() }),
    );
    assert_eq!(auto_desc["isError"], false);
    assert_eq!(auto_desc["structuredContent"]["meta"]["revision"], 0);

    // CUJ 2 failure guard: failing symbol_refresh writes neither file
    let fail_stem = tmp.path().join("cuj2_fail");
    let fail_res = client.call_tool(
        "symbol_refresh",
        json!({
            "circuit": fail_stem.display().to_string(),
            "requested_symbols": ["MissingLib:NoSuchPart"]
        }),
    );
    assert_eq!(fail_res["isError"], true);
    assert!(!tmp.path().join("cuj2_fail.circuit.yaml").exists());
    assert!(!tmp.path().join("cuj2_fail.symbols.kicad_sym").exists());

    // CUJ 3: pre-existing sibling -> CONFLICT with MCP adopt: true hint -> retry with adopt: true
    let cuj3_stem = tmp.path().join("cuj3_adopt");
    fs::write(
        tmp.path().join("cuj3_adopt.symbols.kicad_sym"),
        "(kicad_symbol_lib)\n",
    )
    .expect("seed orphan lockfile");
    let conflict = client.call_tool(
        "init",
        json!({ "circuit": cuj3_stem.display().to_string() }),
    );
    assert_eq!(conflict["isError"], true);
    assert_eq!(conflict["structuredContent"]["error"]["code"], "CONFLICT");
    let msg = conflict["structuredContent"]["error"]["message"]
        .as_str()
        .expect("conflict message");
    assert!(
        msg.contains("adopt: true"),
        "expected MCP adopt hint: {msg}"
    );
    assert!(!msg.contains("netloom "), "unexpected CLI hint: {msg}");

    let adopted = client.call_tool(
        "init",
        json!({ "circuit": cuj3_stem.display().to_string(), "adopt": true }),
    );
    assert_eq!(adopted["isError"], false);
    assert_eq!(
        adopted["structuredContent"]["data"]["created_symbols"],
        false
    );
    assert_eq!(
        adopted["structuredContent"]["data"]["adopted_siblings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (status, stderr) = client.close_and_collect_stderr();
    assert!(status.success(), "netloom mcp exited non-zero: {stderr}");
}
