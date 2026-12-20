# netloom-cli (`src`)

## Overview

Implementation sources for the `netloom` binary crate (`crates/netloom-cli`, `[[bin]] name = "netloom"`). This package provides the command-line interface, project-local Antigravity plugin installer (`agents.rs`), dual-mode `AF_UNIX` IPC / headless disk dispatcher, stdio Model Context Protocol (MCP) server (`rmcp`), synchronous JLCPCB/LCSC parts search and datasheet downloader (`ureq`), and multi-format response renderers (`text`, `json`, `jsonl`) for `netloom-core`.

## Interface

- **Process Entrypoint & CLI (`main.rs`, `cli.rs`)**:
  - `[main.rs:main]`: Process entrypoint returning `std::process::ExitCode` (`ExitCode::SUCCESS` or `ExitCode::FAILURE`).
  - `[cli.rs:Cli]`: Top-level `clap::Parser` (`name = "netloom"`) with global flags `--circuit <PATH>` (`Cli::circuit`, default `netloom_core::persistence::DEFAULT_CIRCUIT_FILE` = `main.circuit.yaml`), `--output-preset <auto|human|agent>` (`Cli::output_preset`, default `OutputPreset::Auto`), `--output-format <text|json|jsonl>` (`Cli::output_format`, default `OutputFormat::Text`), `--headless` (`Cli::headless`), and `--ipc-socket <PATH>` (`Cli::ipc_socket`, overrides `NETLOOM_IPC_SOCKET`).
  - `[cli.rs:OutputPreset]`, `[cli.rs:OutputPreset::resolve]`, `[cli.rs:ResolvedPreset]`: Resolves `Auto | Human | Agent` to `Human | Agent`.
  - `[cli.rs:OutputFormat]`: Output serialization format (`Text`, `Json`, `Jsonl`).
  - `[cli.rs:Command]` subcommands and argument structs:
    - `[cli.rs:Command::Agents]` (`[cli.rs:AgentsArgs]`, `[cli.rs:AgentsSubcommand::Install]`, `[cli.rs:AgentsInstallArgs]`): `agents install [--dir <PATH>]` (installs or updates the embedded 4-file Antigravity plugin bundle under `<dir>/.agents/plugins/netloom/` via `[agents.rs:install_agy_plugin]`).
    - `[cli.rs:Command::Batch]` (`[cli.rs:BatchArgs]`): `batch` (`--file`, `--stdin`, `--expected-revision`, `--save`).
    - `[cli.rs:Command::Check]` (`[cli.rs:CheckArgs]`, `[cli.rs:DiagnosticFormat]`): `check` (`--diagnostic-format <compact|json>`).
    - `[cli.rs:Command::Describe]` (`[cli.rs:DescribeArgs]`): `describe` (`--search`).
    - `[cli.rs:Command::Export]` (`[cli.rs:ExportArgs]`): `export` (`--net`, `--sch`, `--bom`, `--out-dir`).
    - `[cli.rs:Command::Init]` (`[cli.rs:InitArgs]`): `init [--adopt]` (initializes `<circuit>.circuit.yaml` and `<circuit>.symbols.kicad_sym` locally via `CircuitStore::try_new` + `create_circuit`, rendering `ResponseData::Init` through `[format.rs:format_response]`).
    - `[cli.rs:Command::Mcp]`: `mcp` (starts stdio MCP server via `[mcp.rs:run_mcp_server]`).
    - `[cli.rs:Command::Parts]` (`[cli.rs:PartsArgs]`, `[cli.rs:PartsSubcommand]`, `[cli.rs:PartsSearchArgs]`, `[cli.rs:PartsDatasheetArgs]`): `parts search <query> [--basic-only] [--limit <N>]` (default `8`, `DEFAULT_SEARCH_LIMIT`) and `parts datasheet <lcsc_id> [--out-dir <DIR>]` (default `datasheets`; also `[mcp.rs:DEFAULT_DATASHEETS_DIR]`).
    - `[cli.rs:Command::Query]` (`[cli.rs:QueryArgs]`): `query <sql>`.
    - `[cli.rs:Command::ReviewPin]` (`[cli.rs:ReviewPinArgs]`, `[cli.rs:ReviewPinSubcommand]`, `[cli.rs:ReviewPinAddArgs]`, `[cli.rs:ReviewPinReplyArgs]`, `[cli.rs:ReviewPinResolveArgs]`, `[cli.rs:ReviewTargetKindArg]`): `review-pin add --target-kind <circuit|block|component|unit|pin|net> [--target <TARGET>] [--author <AUTHOR>] --body <BODY> [--owner <OWNER>]`, `review-pin reply <id> [--author <AUTHOR>] --body <BODY>` (`--author` defaults to `human`), and `review-pin resolve <id> [--reopen] [--author <AUTHOR>] [--note <NOTE>]`.
    - `[cli.rs:Command::Save]`: `save`.
    - `[cli.rs:Command::Symbol]` (`[cli.rs:SymbolArgs]`, `[cli.rs:SymbolSubcommand::Refresh]`, `[cli.rs:SymbolRefreshArgs]`): `symbol refresh [--kicad-lib-dir <DIR>]... [--local-sym <FILE>]... [--custom-symbol-file <FILE>] [--symbol <ID>]... [--skip-malformed]`.
    - `[cli.rs:Command::Viewport]` (`[cli.rs:ViewportArgs]`, `[cli.rs:ViewportSubcommand]`, `[cli.rs:ViewportFocusArgs]`, `[cli.rs:ViewportHighlightArgs]`): `viewport state | focus <target> | highlight <targets>... | clear`.
- **Project-Local Antigravity Plugin Installer (`agents.rs`)**:
  - Constants: `[agents.rs:PLUGIN_REL_DIR]` (`.agents/plugins/netloom`), `[agents.rs:EMBEDDED_ASSETS]` (`plugin.json`, `mcp_config.json`, `assets/logo.svg`, `skills/netloom/SKILL.md` embedded via `include_bytes!` from `plugins/netloom/`).
  - Types: `[agents.rs:EmbeddedAsset]`, `[agents.rs:FileStatus]` (`Created`, `Updated`, `Unchanged`), `[agents.rs:InstalledFile]`, `[agents.rs:AgentsInstallResult]`.
  - Functions: `[agents.rs:install_agy_plugin]`, `[agents.rs:is_netloom_on_path]`, `[agents.rs:format_install_result]`.
- **Dual-Mode & Headless Dispatcher (`dispatch.rs`)**:
  - `[dispatch.rs:DispatchOptions]`: `{ force_headless: bool, ipc_socket: Option<PathBuf> }`.
  - `[dispatch.rs:InitHintMode]`, `[dispatch.rs:execute_init]`: Shared headless initialization helper used by CLI `netloom init` and MCP `init` with transport-specific sibling-conflict hints.
  - `[dispatch.rs:dispatch_dual_mode]`: Routes `Request` over `AF_UNIX` IPC on Unix with headless fallback.
  - `[dispatch.rs:dispatch_headless]`: Validates paths via `CircuitStore::try_new` and executes `Request` directly against `netloom_core::CircuitStore` on disk.
- **MCP Server (`mcp.rs`)**:
  - `[mcp.rs:NetloomMcpServer]`, `[mcp.rs:NetloomMcpServer::new]`, `[mcp.rs:NetloomMcpServer::get_info]`: `rmcp::ServerHandler` advertising tools capability and `Implementation::new("netloom", netloom_build_info::DISPLAY_VERSION)`.
  - `[mcp.rs:run_mcp_server]`: Runs `NetloomMcpServer` over `rmcp::transport::stdio()` on a multi-threaded Tokio runtime.
  - `[mcp.rs:response_to_call_tool_result]`: Converts `&Response` to `CallToolResult`.
  - Registered MCP tools (14 total, all declaring `output_schema = schema_for_output::<Response>()`):
    - `init` (`[mcp.rs:NetloomMcpServer::init]`, `[mcp.rs:InitParams]`)
    - `describe` (`[mcp.rs:NetloomMcpServer::describe]`, `[mcp.rs:DescribeParams]`)
    - `query` (`[mcp.rs:NetloomMcpServer::query]`, `[mcp.rs:QueryParams]`)
    - `check` (`[mcp.rs:NetloomMcpServer::check]`, `[mcp.rs:CircuitOnlyParams]`)
    - `batch` (`[mcp.rs:NetloomMcpServer::batch]`, `[mcp.rs:BatchParams]`)
    - `save` (`[mcp.rs:NetloomMcpServer::save]`, `[mcp.rs:CircuitOnlyParams]`)
    - `export` (`[mcp.rs:NetloomMcpServer::export]`, `[mcp.rs:ExportParams]`)
    - `review_pin` (`[mcp.rs:NetloomMcpServer::review_pin]`, `[mcp.rs:ReviewPinParams]`)
    - `symbol_refresh` (`[mcp.rs:NetloomMcpServer::symbol_refresh]`, `[mcp.rs:SymbolRefreshParams]`)
    - `parts_search` (`[mcp.rs:NetloomMcpServer::parts_search]`, `[mcp.rs:PartsSearchParams]`)
    - `parts_datasheet` (`[mcp.rs:NetloomMcpServer::parts_datasheet]`, `[mcp.rs:PartsDatasheetParams]`)
    - `viewport_state` (`[mcp.rs:NetloomMcpServer::viewport_state]`, `[mcp.rs:CircuitOnlyParams]`)
    - `viewport_focus` (`[mcp.rs:NetloomMcpServer::viewport_focus]`, `[mcp.rs:ViewportFocusParams]`)
    - `viewport_highlight` (`[mcp.rs:NetloomMcpServer::viewport_highlight]`, `[mcp.rs:ViewportHighlightParams]`)
- **Parts Catalog & Datasheet Client (`parts.rs`)**:
  - Constants: `[parts.rs:DEFAULT_JLCPCB_API_URL]`, `[parts.rs:DEFAULT_JLCSEARCH_API_URL]`, `[parts.rs:ENV_JLCPCB_API_URL]` (`NETLOOM_JLCPCB_API_URL`), `[parts.rs:ENV_JLCSEARCH_API_URL]` (`NETLOOM_JLCSEARCH_API_URL`), `[parts.rs:DEFAULT_SEARCH_LIMIT]` (`8`).
  - `[parts.rs:PartsConfig]`, `[parts.rs:PartsConfig::from_env]`: Endpoint URL configuration.
  - `[parts.rs:PartsError]`, `[parts.rs:PartsError::code]`, `[parts.rs:PartsError::to_payload]`: Error variants (`Validation`, `RateLimited`, `NotFound`, `Network`, `Io`) mapped to `netloom_core::error::ErrorCode` / `netloom_core::protocol::ErrorPayload`.
  - `[parts.rs:PartsClient]`, `[parts.rs:PartsClient::new]`, `[parts.rs:PartsClient::search]`, `[parts.rs:PartsClient::fetch_datasheet]`: Synchronous `ureq` client for catalog search and PDF datasheet caching/download.
  - `[parts.rs:into_response]`, `[parts.rs:normalize_lcsc_id]`: Protocol adapter and LCSC ID normalizer/validator.
- **Response Formatter (`format.rs`)**:
  - `[format.rs:format_response]`: Formats `&Response` according to `ResolvedPreset` (`Human`, `Agent`) and `OutputFormat` (`Text`, `Json`, `Jsonl`).

## Invariants

- **Exit Codes & CLI Parsing (`main.rs`, `cli.rs`)**:
  - `[main.rs:main]` / `[main.rs:run]`: Exits with `ExitCode::SUCCESS` only when `response.ok` is `true` (and `report.passed` is `true` for `ResponseData::Check(report)`); otherwise returns `ExitCode::FAILURE`.
  - `[main.rs:run]`: For `Command::Check`, `--diagnostic-format json` (`DiagnosticFormat::Json`) upgrades `OutputFormat::Text` to `OutputFormat::Json` while leaving `Json`/`Jsonl` unchanged.
  - `[main.rs:parse_batch_request]` / `[mcp.rs:NetloomMcpServer::batch]`: Passes `--save` / `BatchParams::save` directly in `Request::Batch { save, .. }` so Live GUI IPC executes mutation and disk save in a single round-trip; `[dispatch.rs:dispatch_dual_mode]` fails fast with `ErrorCode::Ipc` if a live GUI responds `ok: true, dirty: true` when `save: true` was requested.
  - `[cli.rs:BatchArgs]` / `[main.rs:parse_batch_request]`: `--file` and `--stdin` are mutually exclusive and one is required; batch JSON accepts either `{ expected_revision?, ops }` or a bare `Vec<BatchOp>`, with CLI `--expected-revision` taking precedence over payload `expected_revision`.
  - `[main.rs:parse_symbol_refresh_request]` / `[mcp.rs:NetloomMcpServer::symbol_refresh]`: `--custom-symbol-file` JSON accepts either a single `CustomSymbolSpec` or a `Vec<CustomSymbolSpec>`; `--skip-malformed` / `SymbolRefreshParams::skip_malformed` opts into partial loading of external `.kicad_sym` libraries while keeping Circuit lockfiles strictly validated.
  - `[main.rs:build_review_target_spec]`: For `review-pin add`, `--target` is required and must be non-whitespace for every `--target-kind` except `circuit`.
  - `[main.rs:parse_review_pin_request]`: For `review-pin resolve`, `ReviewPinAction::Resolve.resolved` is `!resolve_args.reopen`.
  - `[cli.rs:ViewportHighlightArgs]`: `viewport highlight` requires at least one target (`required = true, num_args = 1..`).
  - `[cli.rs:OutputPreset::resolve]`: `OutputPreset::Auto` resolves to `ResolvedPreset::Human` iff `std::io::stdout().is_terminal()`, else `ResolvedPreset::Agent`.
- **Project-Local Antigravity Plugin Installer (`agents.rs`)**:
  - `[agents.rs:install_agy_plugin]`: Pre-flight checks `<dir>/.agents/plugins/netloom`, its managed subdirectories (`assets`, `skills`, `skills/netloom`), and all 4 destination paths via `fs::symlink_metadata` before writing; rejects symlinks/non-directories at managed directory paths and directories/special files at destination file paths.
  - `[agents.rs:sync_embedded_asset]` / `[agents.rs:write_file_atomic]`: Skips disk writes when an existing regular file is byte-identical (`FileStatus::Unchanged`), atomically writes missing/changed/symlinked targets via `NamedTempFile::new_in` + `sync_all()` + Unix `0o644` + `persist` (replacing leaf symlinks without following them), and emits a non-fatal warning when `[agents.rs:is_netloom_on_path]` finds no executable regular `netloom` file on `PATH`.
- **IPC & Headless Dispatch (`dispatch.rs`)**:
  - `[dispatch.rs:dispatch_dual_mode]`: Validates and canonicalizes the target **Circuit** path upfront via `netloom_core::ipc::canonicalize_circuit_path`, returning `Response::failure` (`ErrorCode::Validation` or `ErrorCode::Io`, `ExecutionMode::Headless`) on invalid paths before attempting IPC or headless dispatch. On Unix when `!options.force_headless`, uses `options.ipc_socket` or `netloom_core::ipc::resolve_ipc_socket_path()`; on non-Unix or when `force_headless` is `true`, bypasses IPC.
  - `[dispatch.rs:try_dispatch_ipc]`: Enforces a 15-second read/write timeout (`Duration::from_secs(15)`) on `UnixStream`, sends a newline-delimited JSON `IpcEnvelope { circuit: Some(canonical_circuit), request }`, and falls back to headless (`IpcAttempt::FallbackHeadless`) only on `NotFound`, `ConnectionRefused`, or `!response.ok` with `ErrorCode::CircuitMismatch`; all other IPC errors return `Response::failure_payload` with `ExecutionMode::Ipc` and `ErrorCode::Ipc` without falling back.
  - `[dispatch.rs:dispatch_headless]`: Persists only the circuit on `Batch`/`ReviewPin` (`PersistCircuit { circuit: resp.ok, ..Default::default() }`), only symbols on `SymbolRefresh` (`PersistCircuit { symbols: resp.ok, ..Default::default() }`), loads read-only on `Describe`/`Query`/`Check`, treats `Save` as a no-op (`saved: false, already_saved: true, saved_files: []`), and returns `gui_not_running()` payloads for `ViewportState`/`ViewportFocus`/`ViewportHighlight`.
  - `[dispatch.rs:resolve_export_out_dir]`: Blank or `None` `out_dir` defaults to the non-empty parent directory of `store.paths().circuit_yaml`, or `.`.
- **MCP Server (`mcp.rs`)**:
  - `[mcp.rs:run_mcp_server]`: Strict stdout purity—`tracing_subscriber` writes exclusively to `std::io::stderr` with `with_ansi(false)` and default `warn` filter (overridable via `EnvFilter::try_from_default_env()`), reserving `stdout` for `rmcp::transport::stdio()`.
  - `[mcp.rs:NetloomMcpServer::resolve_circuit]`: Trimmed non-empty per-tool `circuit` overrides `default_circuit`; `None` or whitespace-only falls back to `default_circuit`.
  - `[mcp.rs:NetloomMcpServer::dispatch]` / `[mcp.rs:NetloomMcpServer::parts_search]` / `[mcp.rs:NetloomMcpServer::parts_datasheet]`: Blocking `dispatch_dual_mode` calls (via `dispatch`) and lazily shared `Arc<OnceLock<PartsClient>>` calls (in `parts_search` and `parts_datasheet`) always run inside `tokio::task::spawn_blocking`; join panics/cancellations map via `[mcp.rs:internal_join_error]` to `Response::failure_payload` (`ErrorCode::Io`, `ExecutionMode::Headless`, `revision: 0`, `dirty: false`).
  - `[mcp.rs:response_to_call_tool_result]`: Populates `content` with a single `ContentBlock::text` (`ResolvedPreset::Agent`, `OutputFormat::Text`, falling back to JSON or `ok=...`) and `structuredContent` with serialized `Response`, setting `isError: true` whenever `response.ok == false`.
- **Parts Search & Datasheet Download (`parts.rs`)**:
  - `[parts.rs:PartsConfig::from_env]`: Empty or whitespace-only env var overrides fall back to `DEFAULT_JLCPCB_API_URL` / `DEFAULT_JLCSEARCH_API_URL`.
  - `[parts.rs:PartsClient::new]`: Uses `ureq::Agent` with `TlsProvider::NativeTls`, `RootCerts::PlatformVerifier`, 15-second global timeout (`HTTP_TIMEOUT`), and `http_status_as_error(false)`.
  - `[parts.rs:PartsClient::search]`: Rejects empty/whitespace `query` or `limit == 0` with `PartsError::Validation`; `basic_only = true` fetches at least `FILTERED_MIN_FETCH` (50) candidates upstream, filters to `PartsLibraryClass::Basic`, and truncates to `limit`.
  - `[parts.rs:PartsClient::query_with_fallback]`: Queries primary JLCPCB POST endpoint first and falls back to `jlcsearch` GET on any primary error; if both fail, `[parts.rs:combine_provider_errors]` preserves `PartsError::RateLimited` if either returned HTTP 429, otherwise returns a combined `PartsError::Network`.
  - `[parts.rs:normalize_lcsc_id]`: Trims, uppercases, and requires `'C'` followed by one or more ASCII digits.
  - `[parts.rs:PartsClient::fetch_datasheet]`: Reuses `<out_dir>/<lcsc>.pdf` (`cached: true`, `datasheet_url: None`) without network calls iff `[parts.rs:is_valid_pdf_file]` verifies `PDF_MAGIC` (`b"%PDF-"`). On cache miss, requires an ASCII-case-insensitive exact `lcsc` catalog match with at least one datasheet URL candidate, trying JLCPCB's presigned OSS URL (`dataManualFileAccessIdUrl`), then `dataManualUrl`, then `dataManualOfficialLink` in order while preserving the canonical non-expiring `datasheet_url` in `PartsDatasheetResult`.
  - `[parts.rs:PartsClient::download_pdf]` / `[parts.rs:combine_datasheet_errors]` / `[parts.rs:write_file_atomically]`: Maps HTTP 429 -> `RateLimited`, 404/410 -> `NotFound`, other non-2xx -> `Network`; caps body at `MAX_DATASHEET_BYTES` (50 MiB), requires `PDF_MAGIC` (surfacing `content-type` and manual local-cache instructions when non-PDF responses like `text/html` are returned), redacts OSS STS query tokens from error messages, and writes via `NamedTempFile::new_in(out_dir)` + `sync_all()` + atomic persist.
  - `[parts.rs:classify_library]`: Maps `is_basic` -> `Basic`, else `is_preferred` -> `PreferredExtended`, else `Extended`.
- **Output Formatting (`format.rs`)**:
  - `[format.rs:format_response]`: `OutputFormat::Json` uses pretty JSON for `Human` and compact JSON for `Agent`; `OutputFormat::Jsonl` ignores `ResolvedPreset`.
  - `[format.rs:format_jsonl]` / `[format.rs:append_jsonl_data]` / `[format.rs:append_jsonl_describe]`: Emits newline-joined JSON objects starting with `{"kind": "meta", "ok", "meta"}`, optional `{"kind": "error", "error"}`, and variant-tagged data records (`init`, `batch`, `summary`/`block`/`component`/`net`/`review_pin`, `query`/`row`, `check`/`diagnostic`, `review_pin`, `symbol_refresh`, `parts_search`/`part`, `parts_datasheet`, `save`, `export`/`artifact`, `viewport_state`, `viewport_focus`, `viewport_highlight`).
  - `[format.rs:deduplicate_column_names]`: Disambiguates duplicate SQL query column names in JSONL rows by suffixing `_{count}` starting at `_2`.
  - `[format.rs:format_text]`: When `!response.ok`, short-circuits to an error line; when `response.ok` and `response.data` is `None`, returns `"ok"`.
  - `[format.rs:format_symbol_refresh_human]` / `[format.rs:format_symbol_refresh_agent]`: Keep the existing 1-line summary when `report.diagnostics` is empty; when non-empty, cap Human and Agent text output at `MAX_TEXT_SYMBOL_DIAGNOSTICS` (`20`) sanitized lines plus a truncation hint pointing to `--format jsonl` (while JSONL emits the complete lossless `diagnostics` array).
  - `[format.rs:format_query_agent]` / `[format.rs:format_cell_agent]`: Formats TSV rows escaping `\t` to `" "` and `\n` to `"\\n"` to preserve single-line framing.
  - `[format.rs:format_viewport_state_human]`..`[format.rs:format_viewport_highlight_agent]`: Check `ViewportStatus::GuiNotRunning` first before rendering viewport fields.
  - `[format.rs:format_review_target]`: Canonically formats targets as `circuit`, `block:{id}`, `component:{id}`, `unit:{id}`, `pin:{component_id}.{pin_number}`, and `net:{id}`.

## Side Effects

- **Process I/O & Tracing**: `[main.rs:run]` writes formatted output to `stdout`; `[main.rs:main]` writes errors (`netloom: {err:#}`) to `stderr`; `[main.rs:parse_batch_request]` reads `stdin` when `--stdin` is set; `[mcp.rs:run_mcp_server]` initializes global `tracing_subscriber` to `stderr`, reads `RUST_LOG`, starts a multi-threaded Tokio runtime, and performs JSON-RPC 2.0 I/O on `stdin`/`stdout`.
- **Environment Reads**: `[agents.rs:install_agy_plugin]` reads `PATH` (for non-fatal `netloom` availability warning); `[parts.rs:PartsConfig::from_env]` reads `NETLOOM_JLCPCB_API_URL` and `NETLOOM_JLCSEARCH_API_URL`; `[dispatch.rs:dispatch_dual_mode]` delegates to `netloom_core::ipc::resolve_ipc_socket_path()` (reading `NETLOOM_IPC_SOCKET`) when `--ipc-socket` is unset.
- **IPC & Filesystem Access**: `[agents.rs:install_agy_plugin]` creates `<dir>/.agents/plugins/netloom/` subdirectories and atomically writes the 4 embedded Antigravity plugin files with Unix mode `0o644`; `[dispatch.rs:try_dispatch_ipc]` connects to an `AF_UNIX` `UnixStream` and exchanges NDJSON envelopes; `[dispatch.rs:dispatch_headless]` reads board YAML/symbol/layout files and persists circuit or symbol lockfile updates via `CircuitStore::transact_with_symbols`; `[dispatch.rs:dispatch_headless_export]` writes exported KiCad `.net`, `.kicad_sch`, and BOM CSV artifacts via `netloom_core::export::export_to_dir`; `[main.rs:parse_batch_request]` and `[main.rs:parse_symbol_refresh_request]` read JSON files from disk.
- **Network & Datasheet Cache**: `[parts.rs:PartsClient::query_jlcpcb]` sends synchronous HTTPS POST requests; `[parts.rs:PartsClient::query_jlcsearch]` and `[parts.rs:PartsClient::download_pdf]` send synchronous HTTP(S) GET requests; `[parts.rs:is_valid_pdf_file]` reads existing PDF headers; `[parts.rs:write_file_atomically]` creates `out_dir` (`fs::create_dir_all`), creates/syncs a temporary file, and atomically persists `<out_dir>/<lcsc>.pdf`.

## Verification

- Run: `cargo test -p netloom-cli`
