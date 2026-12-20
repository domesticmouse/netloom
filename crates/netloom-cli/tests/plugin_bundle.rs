//! Plugin bundle verification and Phase 3 live AGY verification gate over `netloom mcp` stdio.
//!
//! Verifies:
//! 1. `plugins/netloom/` structure and Antigravity `plugin.json` manifest validity.
//! 2. `plugins/netloom/.mcp.json` and `plugins/netloom/mcp_config.json` parity, stdio transport
//!    registration (`netloom mcp`), and static `mcp-security-audit` checks (no hardcoded secrets,
//!    no shell injection patterns, no unpinned mutable package runners).
//! 3. `plugins/netloom/skills/netloom/SKILL.md` frontmatter, §5.3 collaborative workflow rules,
//!    and canonical `GLOSSARY.md` terminology.
//! 4. All MCP tools discoverable when spawning `netloom` with the exact args from `.mcp.json`.
//! 5. End-to-end Phase 3 verification gate (4-step collaborative loop) through `netloom mcp`
//!    stdio JSON-RPC 2.0 + offline `parts_search`/`parts_datasheet` mock + live `AF_UNIX` IPC.

#![cfg(unix)]

use std::collections::HashSet;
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
use netloom_core::ipc::{IPC_SOCKET_ENV, canonicalize_circuit_path};
use netloom_core::model::Circuit;
use netloom_core::persistence::CircuitStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    ActiveBlockInfo, ExecutionMode, Request, ResolvedViewportTarget, Response, ResponseData,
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

const ALLOWED_PLUGIN_MANIFEST_KEYS: &[&str] = &[
    "name",
    "displayName",
    "version",
    "description",
    "logo",
    "suggestedPrompts",
    "author",
    "homepage",
    "repository",
    "disabled",
];

const MUTABLE_RUNNERS: &[&str] = &[
    "npx", "npx.cmd", "bunx", "bunx.cmd", "npm", "npm.cmd", "pnpm", "pnpm.cmd", "yarn", "yarn.cmd",
    "bun", "bun.cmd", "uvx", "uvx.exe", "uv", "uv.exe", "pipx", "pipx.exe",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

fn plugin_dir() -> PathBuf {
    repo_root().join("plugins/netloom")
}

fn fixture_board_path() -> PathBuf {
    repo_root().join("fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml")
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

fn assert_mcp_config_passes_security_audit(config_path: &Path) -> Value {
    let raw = fs::read_to_string(config_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", config_path.display()));
    let parsed: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", config_path.display()));

    // Check 1: Zero hardcoded secrets.
    let raw_lower = raw.to_ascii_lowercase();
    for forbidden in [
        "bearer ",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "sk-",
        "akia",
        "begin private key",
        "begin rsa private key",
        "api_key",
        "password",
        "secret",
    ] {
        assert!(
            !raw_lower.contains(forbidden),
            "MCP config {} matched forbidden secret marker '{forbidden}'",
            config_path.display()
        );
    }

    let servers = parsed
        .get("mcpServers")
        .and_then(Value::as_object)
        .expect("mcpServers object required");
    assert_eq!(
        servers.len(),
        1,
        "expected exactly 1 MCP server in {}",
        config_path.display()
    );

    let server = servers
        .get("netloom")
        .and_then(Value::as_object)
        .expect("mcpServers.netloom must be an object");
    let command = server
        .get("command")
        .and_then(Value::as_str)
        .expect("mcpServers.netloom.command must be a string");
    let args = server
        .get("args")
        .and_then(Value::as_array)
        .expect("mcpServers.netloom.args must be an array");

    assert_eq!(
        command, "netloom",
        "command must invoke local netloom binary"
    );
    let arg_strs: Vec<&str> = args
        .iter()
        .map(|v| v.as_str().expect("every arg must be a string"))
        .collect();
    assert_eq!(arg_strs, vec!["mcp"], "args must be [\"mcp\"]");

    // Check 2: Zero shell injection patterns in command or args.
    let joined = format!("{command} {}", arg_strs.join(" "));
    for pattern in [
        "$(",
        "`",
        ";",
        "|",
        "&&",
        "||",
        "eval ",
        "bash -c",
        "sh -c",
        "/dev/tcp/",
    ] {
        assert!(
            !joined.contains(pattern),
            "MCP config {} contains shell injection pattern '{pattern}'",
            config_path.display()
        );
    }

    // Check 3: Zero mutable package runners.
    let launcher = command
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(
        !MUTABLE_RUNNERS.contains(&launcher.as_str()),
        "MCP config {} must not use mutable package runner '{launcher}'",
        config_path.display()
    );

    parsed
}

#[test]
fn plugin_manifest_and_mcp_configs_are_valid_and_pass_security_audit() {
    let dir = plugin_dir();
    assert!(dir.is_dir(), "plugins/netloom/ directory must exist");

    // Validate plugin.json manifest against Antigravity plugin schema.
    let manifest_path = dir.join("plugin.json");
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(&manifest_path).expect("read plugins/netloom/plugin.json"),
    )
    .expect("parse plugin.json");
    let obj = manifest
        .as_object()
        .expect("plugin.json root must be a JSON object");

    let allowed: HashSet<&str> = ALLOWED_PLUGIN_MANIFEST_KEYS.iter().copied().collect();
    for key in obj.keys() {
        assert!(
            allowed.contains(key.as_str()),
            "plugin.json contains unknown top-level field '{key}'"
        );
    }

    assert_eq!(obj.get("name").and_then(Value::as_str), Some("netloom"));
    assert!(
        obj.get("description")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    );
    assert_eq!(
        obj.get("version").and_then(Value::as_str),
        Some(env!("CARGO_PKG_VERSION")),
        "plugin.json version must stay aligned with CARGO_PKG_VERSION"
    );

    let logo_rel = obj
        .get("logo")
        .and_then(Value::as_str)
        .expect("plugin.json should declare relative logo path");
    assert!(
        !logo_rel.starts_with('/') && !logo_rel.starts_with("http"),
        "logo must be a relative path inside the plugin directory"
    );
    assert!(
        dir.join(logo_rel).is_file(),
        "logo asset {} must exist",
        dir.join(logo_rel).display()
    );

    let prompts = obj
        .get("suggestedPrompts")
        .and_then(Value::as_array)
        .expect("suggestedPrompts must be an array");
    assert_eq!(prompts.len(), 3, "expected 3 suggestedPrompts");
    for prompt in prompts {
        assert!(prompt.as_str().is_some_and(|s| !s.trim().is_empty()));
    }

    // Validate both .mcp.json (spec §5.3 / issue #14) and mcp_config.json (Antigravity native).
    let dot_mcp = assert_mcp_config_passes_security_audit(&dir.join(".mcp.json"));
    let agy_mcp = assert_mcp_config_passes_security_audit(&dir.join("mcp_config.json"));
    assert_eq!(
        dot_mcp, agy_mcp,
        "plugins/netloom/.mcp.json and plugins/netloom/mcp_config.json must stay identical"
    );
}

#[test]
fn skill_encodes_spec_5_3_workflow_and_canonical_glossary_terms() {
    let skill_path = plugin_dir().join("skills/netloom/SKILL.md");
    let content = fs::read_to_string(&skill_path).expect("read skills/netloom/SKILL.md");

    // Verify YAML frontmatter.
    assert!(
        content.starts_with("---\n"),
        "SKILL.md must begin with YAML frontmatter"
    );
    let rest = &content[4..];
    let end = rest
        .find("\n---\n")
        .expect("SKILL.md must close YAML frontmatter with ---");
    let frontmatter = &rest[..end];
    assert!(
        frontmatter.contains("name: netloom"),
        "SKILL.md frontmatter must declare name: netloom"
    );
    assert!(
        frontmatter.contains("description:"),
        "SKILL.md frontmatter must declare a model-invoked description"
    );
    assert!(
        !frontmatter.contains("disable-model-invocation: true"),
        "netloom skill must remain model-invoked"
    );

    // Verify all §5.3 workflow rules and all 13 MCP tool names are encoded.
    for tool in EXPECTED_TOOLS {
        assert!(
            content.contains(tool),
            "SKILL.md must reference MCP tool '{tool}'"
        );
    }
    for required_workflow_token in [
        "expected_revision",
        "Cmd+Z",
        "gui_not_running",
        "manual_tht",
        "basic_smd",
        "extended_smd",
        "dnp",
        "datasheets/",
    ] {
        assert!(
            content.contains(required_workflow_token),
            "SKILL.md must encode §5.3 workflow detail '{required_workflow_token}'"
        );
    }

    // Verify canonical GLOSSARY.md domain terminology.
    for canonical_term in [
        "Circuit",
        "Symbol Definition",
        "Block",
        "Component",
        "Unit",
        "Pin",
        "No-Connect",
        "Net",
        "Power Rail",
        "Assembly Bucket",
        "Sheet Layout",
        "ERC",
        "ERC Diagnostic",
        "ERC Waiver",
        "Review Pin",
    ] {
        assert!(
            content.contains(canonical_term),
            "SKILL.md must use canonical GLOSSARY.md term '{canonical_term}'"
        );
    }
}

/// Minimal stdio JSON-RPC 2.0 client harness driving `netloom` with `.mcp.json` args.
struct McpStdioClient {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpStdioClient {
    fn spawn_from_mcp_json(
        board_path: &Path,
        sock_path: &Path,
        extra_envs: &[(&str, &str)],
    ) -> Self {
        let dot_mcp: Value = serde_json::from_str(
            &fs::read_to_string(plugin_dir().join(".mcp.json")).expect("read .mcp.json"),
        )
        .expect("parse .mcp.json");
        let args: Vec<String> = dot_mcp["mcpServers"]["netloom"]["args"]
            .as_array()
            .expect("args array")
            .iter()
            .map(|v| v.as_str().expect("arg string").to_owned())
            .collect();

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_netloom"));
        cmd.env(IPC_SOCKET_ENV, sock_path)
            .env("RUST_LOG", "warn")
            .args(["--circuit", board_path.to_str().unwrap()])
            .args(&args)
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
        }
    }

    fn send_frame(&mut self, msg: &Value) {
        let line = serde_json::to_string(msg).expect("serialize json-rpc frame");
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write frame");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush stdin");
    }

    fn read_frame(&mut self) -> Value {
        let mut line = String::new();
        let bytes = self.stdout.read_line(&mut line).expect("read stdout line");
        assert!(bytes > 0, "netloom mcp closed stdout unexpectedly");
        serde_json::from_str(line.trim()).expect("stdout line must be valid JSON-RPC 2.0")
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
        assert_eq!(resp.get("id").and_then(Value::as_u64), Some(id));
        resp
    }

    fn initialize(&mut self) {
        let resp = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "agy-phase3-gate", "version": "0.1.0" }
            }),
        );
        assert!(resp.get("error").is_none(), "initialize failed: {resp}");
        self.send_frame(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }));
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
            "tool '{name}' returned transport error: {resp}"
        );
        resp["result"].clone()
    }

    fn shutdown(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().expect("wait for netloom mcp");
        assert!(status.success(), "netloom mcp exited non-zero: {status}");
    }
}

/// Offline mock HTTP server for `parts_search` and `parts_datasheet`.
struct MockPartsHttpServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockPartsHttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock parts HTTP");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");
        let ds_url = format!("{base_url}/C25804.pdf");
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
                        let req_text = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req_text.lines().next().unwrap_or("");
                        if first_line.starts_with("GET /C25804.pdf") {
                            let pdf = b"%PDF-1.4\n% 10k 0603 basic SMD datasheet\n%%EOF\n";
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
                                                "componentCode": "C25804",
                                                "componentModelEn": "0603WAF1002T5E",
                                                "componentBrandEn": "UNI-ROYAL",
                                                "componentSpecificationEn": "0603",
                                                "componentLibraryType": "base",
                                                "preferredComponentFlag": true,
                                                "stockCount": 500_000,
                                                "componentPrices": [{ "productPrice": 0.0012 }],
                                                "dataManualUrl": ds_url,
                                                "describe": "10kOhm ±1% 100mW 0603 Thick Film Resistor"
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
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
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

struct LiveGuiState {
    circuit: Circuit,
    symbols: SymbolLibrary,
    projection: CircuitProjection,
    dirty: bool,
    undo_stack: Vec<Circuit>,
    selected_component: Option<SelectedComponentInfo>,
    selected_block: Option<ActiveBlockInfo>,
    highlighted_targets: Vec<ResolvedViewportTarget>,
    focused_target: Option<ResolvedViewportTarget>,
}

/// Live `AF_UNIX` NDJSON IPC server backing the Phase 3 MCP verification gate.
struct LiveGuiHarness {
    _sock_dir: TempDir,
    sock_path: PathBuf,
    state: Arc<Mutex<LiveGuiState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LiveGuiHarness {
    fn start(board_path: &Path) -> Self {
        let store = CircuitStore::new(board_path);
        let circuit = store.load_circuit().expect("load circuit");
        let symbols = store.load_symbol_library().expect("load symbols");
        let projection = CircuitProjection::from_circuit(&circuit).expect("build projection");
        let expected_board = canonicalize_circuit_path(board_path).expect("canonicalize board");

        let sock_dir = tempfile::Builder::new()
            .prefix("nl_p3_")
            .tempdir_in("/tmp")
            .expect("create /tmp socket dir");
        let sock_path = sock_dir.path().join("gui.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind AF_UNIX listener");
        listener.set_nonblocking(true).expect("nonblocking");

        let state = Arc::new(Mutex::new(LiveGuiState {
            circuit,
            symbols,
            projection,
            dirty: false,
            undo_stack: Vec::new(),
            selected_component: None,
            selected_block: None,
            highlighted_targets: Vec::new(),
            focused_target: None,
        }));
        let state_bg = Arc::clone(&state);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let reader_stream = stream.try_clone().expect("clone stream");
                        let mut reader = BufReader::new(reader_stream);
                        let mut writer = BufWriter::new(stream);
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            continue;
                        }
                        let wire: WireRequest =
                            serde_json::from_str(line.trim()).expect("parse WireRequest");
                        let env = wire.into_envelope();
                        if let Some(target) = &env.circuit {
                            assert_eq!(
                                canonicalize_circuit_path(target).expect("canonicalize target"),
                                expected_board
                            );
                        }

                        let mut guard = state_bg.lock().expect("lock state");
                        let resp = handle_request(&mut guard, env.request, &store);
                        drop(guard);

                        let payload = serde_json::to_string(&resp).expect("serialize response");
                        let _ = writer.write_all(payload.as_bytes());
                        let _ = writer.write_all(b"\n");
                        let _ = writer.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            _sock_dir: sock_dir,
            sock_path,
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn simulate_human_click_component(&self, refdes: &str) {
        let mut guard = self.state.lock().expect("lock state");
        let comp = guard
            .circuit
            .components
            .iter()
            .find(|c| c.refdes == refdes)
            .expect("component exists")
            .clone();
        guard.selected_block = comp
            .units
            .first()
            .and_then(|u| u.block.as_deref())
            .and_then(|name| guard.circuit.blocks.iter().find(|b| b.name == name))
            .map(|b| ActiveBlockInfo {
                id: b.id.clone(),
                name: b.name.clone(),
            });
        guard.selected_component = Some(SelectedComponentInfo {
            id: comp.id,
            refdes: comp.refdes,
            value: comp.value,
        });
    }
}

impl Drop for LiveGuiHarness {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn handle_request(state: &mut LiveGuiState, request: Request, store: &CircuitStore) -> Response {
    match request {
        Request::Save => {
            store.save_circuit(&state.circuit).expect("save circuit");
            state.dirty = false;
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: state.circuit.revision,
                    dirty: false,
                },
                ResponseData::Save(SaveResult {
                    saved: true,
                    already_saved: false,
                    saved_files: vec!["envelope_follower_u1.circuit.yaml".to_owned()],
                }),
            )
        }
        Request::ViewportState => Response::success(
            ResponseMeta {
                mode: ExecutionMode::Ipc,
                revision: state.circuit.revision,
                dirty: state.dirty,
            },
            ResponseData::ViewportState(Box::new(ViewportStateResult {
                status: ViewportStatus::Ok,
                selected_component: state.selected_component.clone(),
                selected_units: Vec::new(),
                selected_pin: None,
                illuminated_net: None,
                highlighted_targets: state.highlighted_targets.clone(),
                active_block: state.selected_block.clone(),
                active_drawer: None,
                open_review_pin: None,
                camera: Some(ViewportCameraBounds {
                    min_x: 0.0,
                    min_y: 0.0,
                    max_x: 1200.0,
                    max_y: 800.0,
                    zoom: 1.0,
                }),
            })),
        ),
        Request::ViewportFocus { target } => {
            let resolved = resolve_focus_target(&state.circuit, &target).expect("resolve focus");
            state.focused_target = Some(resolved.clone());
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: state.circuit.revision,
                    dirty: state.dirty,
                },
                ResponseData::ViewportFocus(ViewportFocusResult {
                    status: ViewportStatus::Ok,
                    target: Some(resolved),
                    camera: Some(ViewportCameraBounds {
                        min_x: 100.0,
                        min_y: 100.0,
                        max_x: 500.0,
                        max_y: 400.0,
                        zoom: 1.8,
                    }),
                }),
            )
        }
        Request::ViewportHighlight { targets, clear } => {
            let cleared = clear || targets.is_empty();
            let resolved = if cleared {
                Vec::new()
            } else {
                resolve_highlight_targets(&state.circuit, &targets).expect("resolve highlights")
            };
            state.highlighted_targets.clone_from(&resolved);
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: state.circuit.revision,
                    dirty: state.dirty,
                },
                ResponseData::ViewportHighlight(ViewportHighlightResult {
                    status: ViewportStatus::Ok,
                    targets: resolved,
                    cleared,
                }),
            )
        }
        other => {
            let prev = state.circuit.clone();
            let prev_rev = state.circuit.revision;
            let mut resp = execute_with_projection(
                &mut state.circuit,
                &mut state.symbols,
                &mut state.projection,
                other,
                ExecutionMode::Ipc,
            );
            if resp.ok && state.circuit.revision != prev_rev {
                state.undo_stack.push(prev);
                state.dirty = true;
                resp.meta.dirty = true;
            }
            resp
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn phase3_live_agy_verification_gate_over_mcp_stdio() {
    let tmp = TempDir::new().expect("tempdir");
    let board_path = copy_u1_fixture_to(tmp.path());
    let datasheets_dir = tmp.path().join("datasheets");

    let parts_srv = MockPartsHttpServer::start();
    let gui = LiveGuiHarness::start(&board_path);

    let mut client = McpStdioClient::spawn_from_mcp_json(
        &board_path,
        &gui.sock_path,
        &[
            ("NETLOOM_JLCPCB_API_URL", &parts_srv.base_url),
            ("NETLOOM_JLCSEARCH_API_URL", &parts_srv.base_url),
        ],
    );
    client.initialize();

    // Verify all expected tools are discoverable via plugins/netloom/.mcp.json args.
    let list_resp = client.request("tools/list", json!({}));
    let tools = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), EXPECTED_TOOLS.len());
    for expected in EXPECTED_TOOLS {
        assert!(
            tools.iter().any(|t| t["name"].as_str() == Some(*expected)),
            "missing discoverable MCP tool '{expected}'"
        );
    }

    // Step 2 (Sourcing prep): AGY uses parts_search & parts_datasheet for SMD parts.
    let search_res = client.call_tool(
        "parts_search",
        json!({ "query": "10k 0603", "basic_only": true, "limit": 5 }),
    );
    assert_eq!(search_res["isError"], false);
    let smd_match = &search_res["structuredContent"]["data"]["matches"][0];
    assert_eq!(smd_match["lcsc"], "C25804");

    let ds_res = client.call_tool(
        "parts_datasheet",
        json!({
            "lcsc_id": "C25804",
            "out_dir": datasheets_dir.to_str().unwrap(),
        }),
    );
    assert_eq!(ds_res["isError"], false);
    let cached_pdf = ds_res["structuredContent"]["data"]["datasheet_path"]
        .as_str()
        .expect("datasheet_path");
    assert!(Path::new(cached_pdf).is_file(), "cached PDF must exist");

    // Step 1: Ground revision via describe, then build a new EnvelopeFollower stage
    // (SMD resistor + browser-researched THT jack) in ONE atomic undoable batch step.
    let desc = client.call_tool("describe", json!({}));
    assert_eq!(desc["isError"], false);
    assert_eq!(desc["structuredContent"]["meta"]["mode"], "ipc");
    let start_rev = desc["structuredContent"]["meta"]["revision"]
        .as_u64()
        .expect("revision");

    let batch_res = client.call_tool(
        "batch",
        json!({
            "expected_revision": start_rev,
            "ops": [
                {
                    "op": "add_block",
                    "name": "output_monitor_stage",
                    "description": "Buffered monitor tap with SMD series resistor and THT jack"
                },
                {
                    "op": "add_component",
                    "refdes": "R901",
                    "symbol_id": "Device:R",
                    "value": "10k",
                    "footprint": "Resistor_SMD:R_0603_1608Metric",
                    "assembly_bucket": "basic_smd",
                    "sourcing": {
                        "lcsc": "C25804",
                        "mpn": "0603WAF1002T5E",
                        "manufacturer": "UNI-ROYAL",
                        "vendor": "LCSC",
                        "vendor_sku": "C25804",
                        "datasheet_url": smd_match["datasheet_url"],
                        "datasheet_path": cached_pdf,
                        "notes": "JLCPCB Basic SMD 10k 0603 monitor series resistor"
                    },
                    "units": [
                        { "unit_number": 1, "block": "output_monitor_stage" }
                    ]
                },
                {
                    "op": "add_component",
                    "refdes": "J901",
                    "symbol_id": "Connector_Audio:AudioJack2_SwitchT",
                    "value": "PJ398SM_MON",
                    "footprint": "Connector_Audio:Jack_3.5mm_QingPu_WQP-PJ398SM_Vertical_CircularHoles",
                    "assembly_bucket": "manual_tht",
                    "sourcing": {
                        "vendor": "Thonk",
                        "vendor_sku": "PJ398SM",
                        "product_url": "https://www.thonk.co.uk/shop/3-5mm-jacks/",
                        "datasheet_url": "https://www.thonk.co.uk/documents/pj398sm.pdf",
                        "notes": "Browser-researched THT 3.5mm mono jack: pin 1 tip, pin 2 sleeve"
                    },
                    "units": [
                        { "unit_number": 1, "block": "output_monitor_stage" }
                    ]
                },
                {
                    "op": "add_net",
                    "name": "MON_TAP"
                },
                {
                    "op": "connect_pin",
                    "pin": "R901.1",
                    "net": "NET_IN_AC"
                },
                {
                    "op": "connect_pin",
                    "pin": "R901.2",
                    "net": "MON_TAP"
                },
                {
                    "op": "connect_pin",
                    "pin": "J901.T",
                    "net": "MON_TAP"
                },
                {
                    "op": "set_pin_no_connect",
                    "pin": "J901.TN"
                },
                {
                    "op": "connect_pin",
                    "pin": "J901.S",
                    "net": "GND"
                }
            ]
        }),
    );
    assert_eq!(batch_res["isError"], false, "batch failed: {batch_res}");
    assert_eq!(batch_res["structuredContent"]["meta"]["mode"], "ipc");
    assert_eq!(batch_res["structuredContent"]["meta"]["dirty"], true);
    assert_eq!(
        batch_res["structuredContent"]["meta"]["revision"].as_u64(),
        Some(start_rev + 1)
    );
    // Confirm the entire multi-op stage landed as a single undoable step.
    assert_eq!(gui.state.lock().unwrap().undo_stack.len(), 1);

    // Verify browser-researched THT sourcing and SMD sourcing via SQL query.
    let q_res = client.call_tool(
        "query",
        json!({
            "sql": "SELECT c.refdes, c.assembly_bucket, s.vendor, s.vendor_sku, s.lcsc FROM components c JOIN sourcing s ON s.component_id = c.id WHERE c.refdes IN ('R901', 'J901') ORDER BY c.refdes"
        }),
    );
    assert_eq!(q_res["isError"], false);
    let rows = q_res["structuredContent"]["data"]["rows"]
        .as_array()
        .expect("query rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], "J901");
    assert_eq!(rows[0][1], "manual_tht");
    assert_eq!(rows[0][2], "Thonk");
    assert_eq!(rows[0][3], "PJ398SM");
    assert_eq!(rows[1][0], "R901");
    assert_eq!(rows[1][1], "basic_smd");
    assert_eq!(rows[1][4], "C25804");

    // Step 3: AGY illuminates the stage with viewport_focus and viewport_highlight while explaining it.
    let focus_res = client.call_tool(
        "viewport_focus",
        json!({ "target": "output_monitor_stage" }),
    );
    assert_eq!(focus_res["isError"], false);
    assert_eq!(focus_res["structuredContent"]["data"]["status"], "ok");

    let hl_res = client.call_tool(
        "viewport_highlight",
        json!({ "targets": ["R901", "J901", "MON_TAP"] }),
    );
    assert_eq!(hl_res["isError"], false);
    assert_eq!(
        hl_res["structuredContent"]["data"]["targets"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );

    // Step 4: Human clicks a Component and asks "what is this highlighted component doing?"
    // AGY calls viewport_state to identify it without asking for a reference designator.
    gui.simulate_human_click_component("R901");
    let vs_res = client.call_tool("viewport_state", json!({}));
    assert_eq!(vs_res["isError"], false);
    let selected = &vs_res["structuredContent"]["data"]["selected_component"];
    assert_eq!(selected["refdes"], "R901");
    assert_eq!(selected["value"], "10k");
    assert_eq!(
        vs_res["structuredContent"]["data"]["active_block"]["name"],
        "output_monitor_stage"
    );

    // Verify ERC check is clean (0 unwaived errors) before export.
    let erc_res = client.call_tool("check", json!({}));
    assert_eq!(erc_res["isError"], false);
    assert_eq!(
        erc_res["structuredContent"]["data"]["error_count"].as_u64(),
        Some(0),
        "expected 0 ERC errors after wiring output_monitor_stage: {erc_res}"
    );

    client.shutdown();
}

fn collect_relative_files(root: &Path, current: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(current)
        .expect("read dir")
        .map(|e| e.expect("dir entry"))
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_relative_files(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
}

fn run_agents_install_json(project_dir: &Path, path_override: Option<&str>) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_netloom"));
    cmd.args([
        "agents",
        "install",
        "--dir",
        project_dir.to_str().unwrap(),
        "--output-format",
        "json",
    ]);
    if let Some(p) = path_override {
        cmd.env("PATH", p);
    }
    let output = cmd.output().expect("run netloom agents install");
    assert!(
        output.status.success(),
        "netloom agents install failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("valid JSON output")
}

#[test]
fn agents_install_writes_identical_bundle_and_is_idempotent() {
    use std::os::unix::fs::PermissionsExt as _;

    let project_dir = TempDir::new().expect("temp project dir");

    // 1. First install -> all 4 Antigravity-native files created.
    let parsed = run_agents_install_json(project_dir.path(), Some(""));
    assert_eq!(parsed["plugin_name"], "netloom");
    assert_eq!(parsed["plugin_version"], env!("CARGO_PKG_VERSION"));
    assert!(
        parsed["warnings"].as_array().is_some_and(|w| !w.is_empty()),
        "expected PATH warning when PATH is empty: {parsed}"
    );

    // Recursive set-equality against plugins/netloom/ excluding repo-only README.md and Claude's .mcp.json.
    let excluded: HashSet<&str> = ["README.md", ".mcp.json"].into_iter().collect();
    let mut expected_files = Vec::new();
    collect_relative_files(&plugin_dir(), &plugin_dir(), &mut expected_files);
    expected_files.retain(|rel| !excluded.contains(rel.as_str()));
    expected_files.sort();

    let installed_root = project_dir.path().join(".agents/plugins/netloom");
    let mut installed_files = Vec::new();
    collect_relative_files(&installed_root, &installed_root, &mut installed_files);
    installed_files.sort();
    assert_eq!(installed_files, expected_files);

    let reported_files = parsed["files"].as_array().expect("files array");
    assert_eq!(reported_files.len(), expected_files.len());
    for entry in reported_files {
        let rel = entry["path"].as_str().expect("file path");
        assert_eq!(entry["status"], "created", "expected created for {rel}");
        let installed_path = installed_root.join(rel);
        assert_eq!(
            fs::read(&installed_path).expect("read installed asset"),
            fs::read(plugin_dir().join(rel)).expect("read source asset"),
            "byte-for-byte parity failed for {rel}"
        );
        let mode = fs::metadata(&installed_path)
            .expect("installed metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644, "expected 0o644 permissions for {rel}");
    }
    assert_mcp_config_passes_security_audit(&installed_root.join("mcp_config.json"));

    // 2. Second install -> all files unchanged.
    let rerun_json = run_agents_install_json(project_dir.path(), None);
    for entry in rerun_json["files"].as_array().expect("files array") {
        assert_eq!(entry["status"], "unchanged");
    }

    // 3. Modify SKILL.md -> only SKILL.md is updated and restored to match plugins/netloom/.
    let skill_dest = installed_root.join("skills/netloom/SKILL.md");
    fs::write(&skill_dest, b"stale skill content\n").expect("mutate SKILL.md");
    let update_json = run_agents_install_json(project_dir.path(), None);
    for entry in update_json["files"].as_array().expect("files array") {
        let rel = entry["path"].as_str().expect("path");
        let expected_status = if rel == "skills/netloom/SKILL.md" {
            "updated"
        } else {
            "unchanged"
        };
        assert_eq!(entry["status"], expected_status);
    }
    assert_eq!(
        fs::read(&skill_dest).expect("read restored SKILL.md"),
        fs::read(plugin_dir().join("skills/netloom/SKILL.md")).expect("read source SKILL.md")
    );
}

#[test]
fn agents_install_replaces_symlink_without_following_target() {
    use std::os::unix::fs::symlink;

    let project_dir = TempDir::new().expect("temp project dir");
    let outside_dir = TempDir::new().expect("outside dir");
    let sentinel = outside_dir.path().join("sentinel.json");
    fs::write(&sentinel, b"DO NOT TOUCH").expect("write sentinel");

    let installed_root = project_dir.path().join(".agents/plugins/netloom");
    fs::create_dir_all(&installed_root).expect("create installed root");
    symlink(&sentinel, installed_root.join("plugin.json")).expect("create leaf symlink");

    let output = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .args([
            "agents",
            "install",
            "--dir",
            project_dir.path().to_str().unwrap(),
            "--output-format",
            "json",
        ])
        .output()
        .expect("run netloom agents install");
    assert!(
        output.status.success(),
        "expected success replacing leaf symlink: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(&sentinel).expect("read sentinel"),
        b"DO NOT TOUCH",
        "sentinel target outside project must remain untouched"
    );
    let dest = installed_root.join("plugin.json");
    assert!(
        !fs::symlink_metadata(&dest)
            .expect("symlink metadata")
            .file_type()
            .is_symlink(),
        "plugin.json must now be a regular file"
    );
    assert_eq!(
        fs::read(&dest).expect("read installed plugin.json"),
        fs::read(plugin_dir().join("plugin.json")).expect("read source plugin.json")
    );

    let parsed: Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    let plugin_entry = parsed["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|f| f["path"] == "plugin.json")
        .expect("plugin.json entry");
    assert_eq!(plugin_entry["status"], "updated");

    // Symlinking the managed plugin root itself must fail with zero writes to target.
    let project_dir2 = TempDir::new().expect("temp project dir 2");
    let external_root = TempDir::new().expect("external root");
    let plugins_dir = project_dir2.path().join(".agents/plugins");
    fs::create_dir_all(&plugins_dir).expect("create .agents/plugins");
    symlink(external_root.path(), plugins_dir.join("netloom")).expect("symlink plugin root");

    let root_fail = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .args([
            "agents",
            "install",
            "--dir",
            project_dir2.path().to_str().unwrap(),
        ])
        .output()
        .expect("run agents install on symlinked root");
    assert!(!root_fail.status.success());
    assert!(!external_root.path().join("plugin.json").exists());
}

#[test]
fn agents_install_errors_and_output_formats() {
    let temp = TempDir::new().expect("tempdir");

    // Missing directory fails with stderr diagnostic.
    let missing = temp.path().join("does_not_exist");
    let fail_missing = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .args(["agents", "install", "--dir", missing.to_str().unwrap()])
        .output()
        .expect("run on missing dir");
    assert!(!fail_missing.status.success());
    assert!(
        String::from_utf8_lossy(&fail_missing.stderr).contains("does not exist"),
        "expected missing dir error on stderr"
    );

    // Regular file passed to --dir fails with stderr diagnostic.
    let file_path = temp.path().join("not_a_dir");
    fs::write(&file_path, b"hello").expect("write file");
    let fail_file = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .args(["agents", "install", "--dir", file_path.to_str().unwrap()])
        .output()
        .expect("run on file");
    assert!(!fail_file.status.success());
    assert!(
        String::from_utf8_lossy(&fail_file.stderr).contains("not a directory"),
        "expected not-a-directory error on stderr"
    );

    // JSONL emits a single parseable JSON line.
    let proj = TempDir::new().expect("temp project");
    let jsonl_out = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .args([
            "agents",
            "install",
            "--dir",
            proj.path().to_str().unwrap(),
            "--output-format",
            "jsonl",
        ])
        .output()
        .expect("run jsonl");
    assert!(jsonl_out.status.success());
    let jsonl_str = String::from_utf8(jsonl_out.stdout).expect("utf8 jsonl");
    let lines: Vec<&str> = jsonl_str.lines().collect();
    assert_eq!(lines.len(), 1, "jsonl must emit exactly one line");
    let line_json: Value = serde_json::from_str(lines[0]).expect("valid jsonl line");
    assert!(line_json["install_dir"].is_string());
    assert_eq!(line_json["files"].as_array().map(Vec::len), Some(4));

    // Text output prints destination path and reload hint.
    let text_out = Command::new(env!("CARGO_BIN_EXE_netloom"))
        .args([
            "agents",
            "install",
            "--dir",
            proj.path().to_str().unwrap(),
            "--output-format",
            "text",
        ])
        .output()
        .expect("run text");
    assert!(text_out.status.success());
    let text_str = String::from_utf8(text_out.stdout).expect("utf8 text");
    assert!(text_str.contains(".agents/plugins/netloom"));
    assert!(text_str.contains("Reload or reopen"));
}
