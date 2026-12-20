//! Bidirectional stdio MCP server (`netloom mcp`) built on the official `rmcp` SDK.
//!
//! Isolates `rmcp` and `tokio` strictly to `netloom-cli`. Dual-mode tools route through
//! `dispatch_dual_mode()` (with local headless `init` and `PartsClient` for network-optional
//! parts lookup), enforce strict `stdout` purity (newline-delimited JSON-RPC 2.0 on `stdout`;
//! `tracing_subscriber` exclusively on `stderr`), and return structured `CallToolResult` values
//! with concise LLM-readable `content` text, `schemars`-backed `structuredContent`, and
//! `isError: true` for domain/validation failures.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use netloom_core::error::ErrorCode;
use netloom_core::protocol::{
    BatchOp, ErrorPayload, ExecutionMode, Request, Response, ResponseData, ResponseMeta,
    ReviewPinAction,
};
use netloom_core::symbol::CustomSymbolSpec;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::schema_for_output;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tracing_subscriber::EnvFilter;

use crate::cli::{OutputFormat, ResolvedPreset};
use crate::dispatch::{DispatchOptions, InitHintMode, dispatch_dual_mode, execute_init};
use crate::format::format_response;
use crate::parts::{DEFAULT_SEARCH_LIMIT, PartsClient, PartsConfig, into_response};

const DEFAULT_DATASHEETS_DIR: &str = "datasheets";

const fn default_search_limit() -> usize {
    DEFAULT_SEARCH_LIMIT
}

fn default_datasheets_dir() -> String {
    DEFAULT_DATASHEETS_DIR.to_owned()
}

/// Parameters for the `init` tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct InitParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`;
    /// pass an absolute path in shared long-lived MCP sessions).
    #[serde(default)]
    pub circuit: Option<String>,
    /// When `true`, preserve pre-existing sibling files (`.symbols.kicad_sym`, `.layout.yaml`)
    /// if `<circuit>.circuit.yaml` is missing.
    #[serde(default)]
    pub adopt: bool,
}

/// Parameters for tools that only accept an optional board path override (`check`, `save`, `viewport_state`).
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CircuitOnlyParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
}

/// Parameters for the `describe` tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DescribeParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// Optional case-insensitive substring filter across Blocks, Components, Sourcing, and Nets.
    #[serde(default)]
    pub search: Option<String>,
}

/// Parameters for the `query` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueryParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// Read-only SQL query (`SELECT`, `WITH`, `VALUES`, `EXPLAIN`) against the `:memory:` Circuit projection.
    pub sql: String,
}

/// Parameters for the `batch` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// Optional optimistic concurrency guard; fails with `CONFLICT` if Circuit revision differs.
    #[serde(default)]
    pub expected_revision: Option<u64>,
    /// Ordered atomic mutation operations to apply.
    pub ops: Vec<BatchOp>,
    /// When `true`, immediately persist to disk after applying the batch in Live GUI IPC mode.
    #[serde(default)]
    pub save: bool,
}

/// Parameters for the `export` tool (KiCad 10 `.net`, `.kicad_sch`, and JLCPCB BOM CSV handoff).
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ExportParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// Export deterministic KiCad 10 netlist (`.net`, version E).
    #[serde(default)]
    pub net: bool,
    /// Export flattened KiCad 10 schematic (`.kicad_sch`).
    #[serde(default)]
    pub sch: bool,
    /// Export 4-column JLCPCB SMD BOM CSV.
    #[serde(default)]
    pub bom: bool,
    /// Optional output directory for generated handoff artifacts.
    #[serde(default)]
    pub out_dir: Option<String>,
}

/// Parameters for the `review_pin` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReviewPinParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// Review Pin collaboration action (`add`, `reply`, or `resolve`).
    #[serde(flatten)]
    pub action: ReviewPinAction,
}

/// Parameters for the `symbol_refresh` tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SymbolRefreshParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// KiCad 10 symbol library directories containing `<LibName>.kicad_sym` files.
    #[serde(default)]
    pub kicad_lib_dirs: Vec<String>,
    /// Project-local `.kicad_sym` files (e.g., LCSC/EasyEDA-generated symbols).
    #[serde(default)]
    pub local_sym_files: Vec<String>,
    /// Inline pin-only custom Symbol Definitions to materialize into the lockfile.
    #[serde(default)]
    pub custom_symbols: Vec<CustomSymbolSpec>,
    /// Additional `symbol_id`s to lock beyond those already referenced by the Circuit.
    #[serde(default)]
    pub requested_symbols: Vec<String>,
    /// Opt-in partial loading for external `.kicad_sym` libraries (`local_sym_files` and
    /// `kicad_lib_dirs`): skip unrelated malformed `(symbol ...)` entries and return structured
    /// diagnostics. Never weakens `<circuit>.symbols.kicad_sym` lockfile validation.
    #[serde(default)]
    pub skip_malformed: bool,
}

/// Parameters for the `parts_search` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartsSearchParams {
    /// Search query (e.g., `"TL074"`, `"10k 0603"`, `"C6972"`).
    pub query: String,
    /// Return only JLCPCB Basic SMD library parts.
    #[serde(default)]
    pub basic_only: bool,
    /// Maximum number of catalog matches to return (defaults to 8).
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

/// Parameters for the `parts_datasheet` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartsDatasheetParams {
    /// LCSC part number (e.g., `"C6972"`).
    pub lcsc_id: String,
    /// Local directory where `<lcsc_id>.pdf` will be cached atomically (defaults to `"datasheets"`).
    #[serde(default = "default_datasheets_dir")]
    pub out_dir: String,
}

/// Parameters for the `viewport_focus` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ViewportFocusParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// Target Component, Unit, Block, or Net addressed by UUID or name (e.g., `"U1"`, `"U1.1"`, `"PRE"`).
    pub target: String,
}

/// Parameters for the `viewport_highlight` tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ViewportHighlightParams {
    /// Optional path to `<circuit>.circuit.yaml` or `<circuit>` stem (defaults to server `--circuit`).
    #[serde(default)]
    pub circuit: Option<String>,
    /// One or more target Components, Units, or Nets addressed by UUID or name.
    #[serde(default)]
    pub targets: Vec<String>,
    /// When `true`, clears all active viewport highlights (also cleared when `targets` is empty).
    #[serde(default)]
    pub clear: bool,
}

/// MCP server handler exposing the Netloom MCP tools over `stdio`.
#[derive(Clone)]
pub struct NetloomMcpServer {
    default_circuit: PathBuf,
    dispatch_options: DispatchOptions,
    parts_client: Arc<OnceLock<PartsClient>>,
    tool_router: ToolRouter<Self>,
}

impl NetloomMcpServer {
    /// Creates a new `NetloomMcpServer` bound to `default_circuit` and `dispatch_options`.
    pub fn new(default_circuit: PathBuf, dispatch_options: DispatchOptions) -> Self {
        Self {
            default_circuit,
            dispatch_options,
            parts_client: Arc::new(OnceLock::new()),
            tool_router: Self::tool_router(),
        }
    }

    fn resolve_circuit(&self, override_circuit: Option<&str>) -> PathBuf {
        override_circuit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| self.default_circuit.clone(), PathBuf::from)
    }

    async fn dispatch(&self, circuit: Option<&str>, request: Request) -> CallToolResult {
        let circuit_path = self.resolve_circuit(circuit);
        let opts = self.dispatch_options.clone();
        let response = match tokio::task::spawn_blocking(move || {
            dispatch_dual_mode(&circuit_path, request, &opts)
        })
        .await
        {
            Ok(resp) => resp,
            Err(err) => internal_join_error(&err),
        };
        response_to_call_tool_result(&response)
    }
}

#[tool_router]
impl NetloomMcpServer {
    /// Initializes a new `<circuit>.circuit.yaml` and `<circuit>.symbols.kicad_sym` locally on disk.
    #[tool(
        name = "init",
        description = "Initialize a new <circuit>.circuit.yaml and <circuit>.symbols.kicad_sym locally on disk (always headless; does not open or switch an already-running netloom-gui window). Pass an absolute circuit path in shared long-lived MCP sessions, and set adopt=true to preserve pre-existing sibling files.",
        output_schema = schema_for_output::<Response>(),
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn init(&self, Parameters(params): Parameters<InitParams>) -> CallToolResult {
        let circuit_path = self.resolve_circuit(params.circuit.as_deref());
        let adopt = params.adopt;
        let response = match tokio::task::spawn_blocking(move || {
            execute_init(&circuit_path, adopt, InitHintMode::Mcp)
        })
        .await
        {
            Ok(resp) => resp,
            Err(err) => internal_join_error(&err),
        };
        response_to_call_tool_result(&response)
    }

    /// Progressive-discovery summary of the Circuit (Blocks, Components, Sourcing, Nets, Review Pins).
    #[tool(
        name = "describe",
        description = "Return a progressive-discovery summary of the Circuit (Blocks, Components, Units, Nets, Sourcing, and Review Pins), optionally filtered by a case-insensitive search substring.",
        output_schema = schema_for_output::<Response>(),
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    async fn describe(&self, Parameters(params): Parameters<DescribeParams>) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::Describe {
                search: params.search,
            },
        )
        .await
    }

    /// Executes a read-only SQL query against the derived `:memory:` SQLite read projection.
    #[tool(
        name = "query",
        description = "Execute a read-only SQL query (SELECT, WITH, VALUES, EXPLAIN) against the derived :memory: SQLite Circuit projection (blocks, components, units, pins, nets, erc_waivers, review_pins, sourcing).",
        output_schema = schema_for_output::<Response>(),
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    async fn query(&self, Parameters(params): Parameters<QueryParams>) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::Query { sql: params.sql },
        )
        .await
    }

    /// Evaluates deterministic Electrical Rules Check (ERC) against the Circuit.
    #[tool(
        name = "check",
        description = "Run deterministic Electrical Rules Check (ERC) against the Circuit and return all active and waived diagnostics.",
        output_schema = schema_for_output::<Response>(),
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    async fn check(&self, Parameters(params): Parameters<CircuitOnlyParams>) -> CallToolResult {
        self.dispatch(params.circuit.as_deref(), Request::Check)
            .await
    }

    /// Atomically applies a batch of Circuit mutations with optional optimistic concurrency check.
    #[tool(
        name = "batch",
        description = "Atomically apply a sequence of Circuit mutations (add/rename/remove blocks, components, nets; connect/disconnect/no-connect pins; assign unit blocks; add/remove ERC waivers). Applies as one undoable Cmd+Z step in Live GUI mode or saves atomically under .lock in headless mode.",
        output_schema = schema_for_output::<Response>(),
        annotations(destructive_hint = false, idempotent_hint = false)
    )]
    async fn batch(&self, Parameters(params): Parameters<BatchParams>) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::Batch {
                expected_revision: params.expected_revision,
                ops: params.ops,
                save: params.save,
            },
        )
        .await
    }

    /// Persists dirty in-memory edits to disk in Live GUI mode (no-op `already_saved` in headless mode).
    #[tool(
        name = "save",
        description = "Persist any unsaved in-memory GUI edits to disk atomically (returns already_saved in headless mode).",
        output_schema = schema_for_output::<Response>(),
        annotations(idempotent_hint = true)
    )]
    async fn save(&self, Parameters(params): Parameters<CircuitOnlyParams>) -> CallToolResult {
        self.dispatch(params.circuit.as_deref(), Request::Save)
            .await
    }

    /// Exports deterministic KiCad 10 handoff artifacts (`.net` netlist, flattened `.kicad_sch`
    /// schematic, and 4-column JLCPCB BOM CSV).
    #[tool(
        name = "export",
        description = "Export deterministic KiCad 10 handoff artifacts (.net version E netlist, flattened .kicad_sch schematic with embedded lib_symbols and PWR_FLAG generation, and 4-column JLCPCB SMD BOM CSV). Defaults to all three formats (net + sch + bom) when no format flags are specified.",
        output_schema = schema_for_output::<Response>(),
        annotations(read_only_hint = false, idempotent_hint = true)
    )]
    async fn export(&self, Parameters(params): Parameters<ExportParams>) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::Export {
                net: params.net,
                sch: params.sch,
                bom: params.bom,
                out_dir: params.out_dir,
            },
        )
        .await
    }

    /// Creates, replies to, or resolves a persisted Review Pin thread.
    #[tool(
        name = "review_pin",
        description = "Create, reply to, or resolve/reopen a persisted non-electrical Review Pin thread anchored to a Circuit entity.",
        output_schema = schema_for_output::<Response>(),
        annotations(destructive_hint = false, idempotent_hint = false)
    )]
    async fn review_pin(&self, Parameters(params): Parameters<ReviewPinParams>) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::ReviewPin {
                action: params.action,
            },
        )
        .await
    }

    /// Refreshes the flattened `<circuit>.symbols.kicad_sym` lockfile.
    #[tool(
        name = "symbol_refresh",
        description = "Refresh the flattened <circuit>.symbols.kicad_sym Symbol Definition lockfile from KiCad 10 library directories, local .kicad_sym files, and/or inline custom symbol specs. Set skip_malformed=true to opt into skipping unrelated malformed (symbol ...) entries in external .kicad_sym libraries with structured diagnostics; lockfiles remain strictly validated, and malformed requested symbols fail with fallback guidance when a lower-precedence valid copy exists.",
        output_schema = schema_for_output::<Response>(),
        annotations(destructive_hint = false, idempotent_hint = true)
    )]
    async fn symbol_refresh(
        &self,
        Parameters(params): Parameters<SymbolRefreshParams>,
    ) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::SymbolRefresh {
                kicad_lib_dirs: params.kicad_lib_dirs,
                local_sym_files: params.local_sym_files,
                custom_symbols: params.custom_symbols,
                requested_symbols: params.requested_symbols,
                skip_malformed: params.skip_malformed,
            },
        )
        .await
    }

    /// Searches the JLCPCB/LCSC SMD parts catalog.
    #[tool(
        name = "parts_search",
        description = "Search the JLCPCB/LCSC SMD parts catalog and return structured matches with LCSC numbers, library tier, stock, pricing, and datasheet URLs.",
        output_schema = schema_for_output::<Response>(),
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn parts_search(
        &self,
        Parameters(params): Parameters<PartsSearchParams>,
    ) -> CallToolResult {
        let parts_client = Arc::clone(&self.parts_client);
        let response = match tokio::task::spawn_blocking(move || {
            let client = parts_client.get_or_init(|| PartsClient::new(PartsConfig::from_env()));
            into_response(
                client.search(&params.query, params.basic_only, params.limit),
                ResponseData::PartsSearch,
            )
        })
        .await
        {
            Ok(resp) => resp,
            Err(err) => internal_join_error(&err),
        };
        response_to_call_tool_result(&response)
    }

    /// Downloads and caches an LCSC datasheet PDF locally.
    #[tool(
        name = "parts_datasheet",
        description = "Download and atomically cache an LCSC datasheet PDF into datasheets/<lcsc_id>.pdf (reusing any valid cached PDF).",
        output_schema = schema_for_output::<Response>(),
        annotations(open_world_hint = true, idempotent_hint = true)
    )]
    async fn parts_datasheet(
        &self,
        Parameters(params): Parameters<PartsDatasheetParams>,
    ) -> CallToolResult {
        let parts_client = Arc::clone(&self.parts_client);
        let response = match tokio::task::spawn_blocking(move || {
            let client = parts_client.get_or_init(|| PartsClient::new(PartsConfig::from_env()));
            into_response(
                client.fetch_datasheet(&params.lcsc_id, Path::new(&params.out_dir)),
                ResponseData::PartsDatasheet,
            )
        })
        .await
        {
            Ok(resp) => resp,
            Err(err) => internal_join_error(&err),
        };
        response_to_call_tool_result(&response)
    }

    /// Reads the live GUI viewport state (selection, illuminated Net, highlights, camera bounds, active drawer).
    #[tool(
        name = "viewport_state",
        description = "Read the live netloom-gui viewport state (selected Component/Unit/Pin, illuminated Net, highlighted targets, active Block/drawer, camera bounds, and open Review Pin). Returns non-fatal { status: \"gui_not_running\" } in headless mode.",
        output_schema = schema_for_output::<Response>(),
        annotations(read_only_hint = true, idempotent_hint = true)
    )]
    async fn viewport_state(
        &self,
        Parameters(params): Parameters<CircuitOnlyParams>,
    ) -> CallToolResult {
        self.dispatch(params.circuit.as_deref(), Request::ViewportState)
            .await
    }

    /// Smoothly pans and zooms the live GUI camera to a target Component, Unit, Block, or Net.
    #[tool(
        name = "viewport_focus",
        description = "Pan and zoom the live netloom-gui camera to frame a target Component, Unit, Block, or Net addressed by UUID or name. Returns non-fatal { status: \"gui_not_running\" } in headless mode.",
        output_schema = schema_for_output::<Response>(),
        annotations(idempotent_hint = true)
    )]
    async fn viewport_focus(
        &self,
        Parameters(params): Parameters<ViewportFocusParams>,
    ) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::ViewportFocus {
                target: params.target,
            },
        )
        .await
    }

    /// Illuminates target Components, Units, or Nets on the live GUI canvas and corner minimap, or clears highlights.
    #[tool(
        name = "viewport_highlight",
        description = "Illuminate one or more target Components, Units, or Nets across the live netloom-gui canvas and corner minimap, or clear highlights when clear=true or targets is empty. Returns non-fatal { status: \"gui_not_running\" } in headless mode.",
        output_schema = schema_for_output::<Response>(),
        annotations(idempotent_hint = true)
    )]
    async fn viewport_highlight(
        &self,
        Parameters(params): Parameters<ViewportHighlightParams>,
    ) -> CallToolResult {
        self.dispatch(
            params.circuit.as_deref(),
            Request::ViewportHighlight {
                targets: params.targets,
                clear: params.clear,
            },
        )
        .await
    }
}

// `rmcp`'s `#[tool_handler]` macro expands to an async trait impl without `.await`.
// Keep `#[allow]` rather than `#[expect]` because `unknown_lints` guards older toolchains.
#[allow(unknown_lints, clippy::unused_async_trait_impl)]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for NetloomMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "netloom",
                netloom_build_info::DISPLAY_VERSION,
            ))
            .with_instructions(
                "Netloom bidirectional circuit-capture MCP server. Call `init` to create a new Circuit on disk, `describe` or `query` to ground entity IDs and revision before `batch` edits, `viewport_state` to read live GUI selection, and `viewport_focus`/`viewport_highlight` to steer the GUI canvas.",
            )
    }
}

/// Converts a protocol `Response` into a structured `CallToolResult` with concise LLM-readable
/// text in `content`, the full `schemars`-typed `Response` in `structuredContent`, and
/// `isError: true` whenever `response.ok == false`.
pub fn response_to_call_tool_result(response: &Response) -> CallToolResult {
    let text =
        format_response(response, ResolvedPreset::Agent, OutputFormat::Text).unwrap_or_else(|_| {
            serde_json::to_string(response).unwrap_or_else(|_| format!("ok={}", response.ok))
        });
    let structured =
        serde_json::to_value(response).unwrap_or_else(|_| json!({ "ok": response.ok }));
    let mut result = if response.ok {
        CallToolResult::structured(structured)
    } else {
        CallToolResult::structured_error(structured)
    };
    result.content = vec![ContentBlock::text(text)];
    result
}

fn internal_join_error(err: &tokio::task::JoinError) -> Response {
    Response::failure_payload(
        ResponseMeta {
            mode: ExecutionMode::Headless,
            revision: 0,
            dirty: false,
        },
        ErrorPayload {
            code: ErrorCode::Io,
            message: format!("internal MCP worker failure: {err}"),
            expected_revision: None,
            actual_revision: None,
        },
    )
}

/// Initializes `stderr`-only `tracing_subscriber` and runs the `netloom mcp` stdio server.
pub fn run_mcp_server(default_circuit: PathBuf, dispatch_options: DispatchOptions) -> Result<()> {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(env_filter)
        .try_init();

    tracing::info!(
        circuit = %default_circuit.display(),
        force_headless = dispatch_options.force_headless,
        "starting netloom stdio MCP server"
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize Tokio runtime for netloom mcp")?;

    runtime.block_on(async move {
        let server = NetloomMcpServer::new(default_circuit, dispatch_options);
        let service = server
            .serve(rmcp::transport::stdio())
            .await
            .context("failed to start netloom MCP stdio transport")?;
        let quit_reason = service
            .waiting()
            .await
            .context("netloom MCP stdio server exited with error")?;
        tracing::info!(?quit_reason, "netloom stdio MCP server stopped");
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use netloom_core::protocol::SaveResult;
    use serde_json::Value;

    const EXPECTED_TOOL_NAMES: &[&str] = &[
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

    #[test]
    fn server_info_and_tool_router_expose_all_tools_with_schemas() {
        let server = NetloomMcpServer::new(
            PathBuf::from("main.circuit.yaml"),
            DispatchOptions::default(),
        );

        let info = server.get_info();
        assert!(info.capabilities.tools.is_some());
        assert_eq!(info.server_info.name, "netloom");
        assert_eq!(
            info.server_info.version,
            netloom_build_info::DISPLAY_VERSION
        );
        assert!(info.instructions.as_deref().is_some_and(|s| !s.is_empty()));

        let tools = server.tool_router.list_all();
        assert_eq!(tools.len(), EXPECTED_TOOL_NAMES.len());

        for expected in EXPECTED_TOOL_NAMES {
            let tool = tools
                .iter()
                .find(|t| t.name == *expected)
                .unwrap_or_else(|| panic!("missing MCP tool '{expected}'"));
            assert!(
                tool.description.as_deref().is_some_and(|d| !d.is_empty()),
                "tool '{expected}' must have a non-empty description"
            );
            assert_eq!(
                tool.input_schema.get("type").and_then(Value::as_str),
                Some("object"),
                "tool '{expected}' inputSchema must have root type=object"
            );
            assert!(
                tool.output_schema.is_some(),
                "tool '{expected}' must expose a schemars outputSchema"
            );
        }
    }

    #[test]
    fn resolve_circuit_honors_override_and_trims_whitespace() {
        let server = NetloomMcpServer::new(
            PathBuf::from("default.circuit.yaml"),
            DispatchOptions::default(),
        );
        assert_eq!(
            server.resolve_circuit(None),
            PathBuf::from("default.circuit.yaml")
        );
        assert_eq!(
            server.resolve_circuit(Some("   ")),
            PathBuf::from("default.circuit.yaml")
        );
        assert_eq!(
            server.resolve_circuit(Some("  custom.circuit.yaml  ")),
            PathBuf::from("custom.circuit.yaml")
        );
    }

    #[test]
    fn response_to_call_tool_result_maps_success_and_error_cleanly() {
        let ok_resp = Response::success(
            ResponseMeta {
                mode: ExecutionMode::Headless,
                revision: 3,
                dirty: false,
            },
            ResponseData::Save(SaveResult {
                saved: false,
                already_saved: true,
                saved_files: Vec::new(),
            }),
        );
        let ok_result = response_to_call_tool_result(&ok_resp);
        assert_eq!(ok_result.is_error, Some(false));
        assert_eq!(ok_result.content.len(), 1);
        let structured = ok_result
            .structured_content
            .as_ref()
            .expect("structured_content");
        assert_eq!(structured["ok"], true);
        assert_eq!(structured["meta"]["revision"], 3);

        let err_resp = Response::failure_payload(
            ResponseMeta {
                mode: ExecutionMode::Headless,
                revision: 3,
                dirty: false,
            },
            ErrorPayload {
                code: ErrorCode::Conflict,
                message: "revision conflict: expected 2, actual 3".to_owned(),
                expected_revision: Some(2),
                actual_revision: Some(3),
            },
        );
        let err_result = response_to_call_tool_result(&err_resp);
        assert_eq!(err_result.is_error, Some(true));
        let structured_err = err_result
            .structured_content
            .as_ref()
            .expect("structured_content");
        assert_eq!(structured_err["ok"], false);
        assert_eq!(structured_err["error"]["code"], "CONFLICT");
        assert_eq!(structured_err["error"]["expected_revision"], 2);
        assert_eq!(structured_err["error"]["actual_revision"], 3);
    }

    #[test]
    fn default_helpers_match_cli_constants() {
        assert_eq!(default_search_limit(), DEFAULT_SEARCH_LIMIT);
        assert_eq!(default_datasheets_dir(), "datasheets");
    }

    #[test]
    fn parts_client_is_initialized_lazily_and_reused_across_calls() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let server = NetloomMcpServer::new(PathBuf::from("circuit"), DispatchOptions::default());
        assert!(
            server.parts_client.get().is_none(),
            "PartsClient must not initialize eagerly during NetloomMcpServer::new"
        );

        // Non-parts helpers leave parts_client uninitialized.
        assert_eq!(server.resolve_circuit(None), PathBuf::from("circuit"));
        assert!(server.parts_client.get().is_none());

        // Validation-failing parts_search initializes the shared client once without network I/O.
        let res1 = rt.block_on(server.parts_search(Parameters(PartsSearchParams {
            query: "   ".to_owned(),
            basic_only: false,
            limit: 5,
        })));
        assert_eq!(res1.is_error, Some(true));
        let first_ptr = std::ptr::from_ref(
            server
                .parts_client
                .get()
                .expect("PartsClient should initialize on first parts_search"),
        );

        let res2 = rt.block_on(server.parts_datasheet(Parameters(PartsDatasheetParams {
            lcsc_id: "not-an-lcsc".to_owned(),
            out_dir: "datasheets".to_owned(),
        })));
        assert_eq!(res2.is_error, Some(true));
        let second_ptr = std::ptr::from_ref(server.parts_client.get().unwrap());
        assert_eq!(first_ptr, second_ptr, "PartsClient instance must be reused");
    }

    #[test]
    fn mcp_init_creates_circuit_and_handles_sibling_adoption() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let server = NetloomMcpServer::new(
            dir.path().join("default.circuit.yaml"),
            DispatchOptions::default(),
        );

        // 1. Fresh creation
        let fresh_stem = dir.path().join("envelope-follower");
        let created = rt.block_on(server.init(Parameters(InitParams {
            circuit: Some(fresh_stem.display().to_string()),
            adopt: false,
        })));
        assert_eq!(created.is_error, Some(false));
        let structured = created.structured_content.as_ref().unwrap();
        assert_eq!(structured["ok"], true);
        assert_eq!(structured["data"]["name"], "envelope-follower");
        assert_eq!(structured["data"]["created_symbols"], true);
        assert!(dir.path().join("envelope-follower.circuit.yaml").exists());
        assert!(
            dir.path()
                .join("envelope-follower.symbols.kicad_sym")
                .exists()
        );

        // 2. Pre-existing sibling returns CONFLICT with MCP-native adopt: true hint
        let orphan_stem = dir.path().join("orphan");
        std::fs::write(
            dir.path().join("orphan.symbols.kicad_sym"),
            "(kicad_symbol_lib)\n",
        )
        .unwrap();
        let conflict = rt.block_on(server.init(Parameters(InitParams {
            circuit: Some(orphan_stem.display().to_string()),
            adopt: false,
        })));
        assert_eq!(conflict.is_error, Some(true));
        let err = &conflict.structured_content.as_ref().unwrap()["error"];
        assert_eq!(err["code"], "CONFLICT");
        let msg = err["message"].as_str().unwrap();
        assert!(msg.contains("adopt: true"), "expected MCP hint: {msg}");
        assert!(!msg.contains("netloom "), "unexpected CLI hint: {msg}");

        // 3. Retry with adopt=true succeeds
        let adopted = rt.block_on(server.init(Parameters(InitParams {
            circuit: Some(orphan_stem.display().to_string()),
            adopt: true,
        })));
        assert_eq!(adopted.is_error, Some(false));
        let adopted_data = &adopted.structured_content.as_ref().unwrap()["data"];
        assert_eq!(adopted_data["created_symbols"], false);
        assert_eq!(
            adopted_data["adopted_siblings"].as_array().unwrap().len(),
            1
        );
    }
}
