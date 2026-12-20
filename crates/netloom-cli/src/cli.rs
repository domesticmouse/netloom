//! Clap argument definitions for the `netloom` CLI.

use std::io::IsTerminal;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use netloom_core::persistence::DEFAULT_CIRCUIT_FILE;

/// Netloom CLI — layout-free circuit capture and KiCad 10 handoff toolkit.
#[derive(Debug, Parser)]
#[command(name = "netloom", version = netloom_build_info::DISPLAY_VERSION, about)]
pub struct Cli {
    /// Path to `<circuit>.circuit.yaml` or `<circuit>` stem.
    #[arg(long, global = true, default_value = DEFAULT_CIRCUIT_FILE)]
    pub circuit: PathBuf,

    /// Output preset controlling verbosity and formatting (`auto` detects TTY).
    #[arg(long, global = true, value_enum, default_value_t = OutputPreset::Auto)]
    pub output_preset: OutputPreset,

    /// Output encoding format.
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Text)]
    pub output_format: OutputFormat,

    /// Force headless disk execution instead of routing through a running `netloom-gui` IPC socket.
    #[arg(long, global = true)]
    pub headless: bool,

    /// Optional explicit `AF_UNIX` IPC socket path (overrides `NETLOOM_IPC_SOCKET`).
    #[arg(long = "ipc-socket", global = true, value_name = "PATH")]
    pub ipc_socket: Option<PathBuf>,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Output preset (BAML-style human vs. token-efficient agent view).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputPreset {
    /// Automatically selects `human` on a TTY and `agent` when piped/non-TTY.
    Auto,
    /// Human-readable aligned output.
    Human,
    /// Compact, token-efficient agent output.
    Agent,
}

/// Resolved concrete output preset after TTY detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedPreset {
    /// Human-readable presentation.
    Human,
    /// Token-efficient agent presentation.
    Agent,
}

impl OutputPreset {
    /// Resolves `Auto` using `std::io::stdout().is_terminal()`.
    pub fn resolve(self) -> ResolvedPreset {
        match self {
            Self::Human => ResolvedPreset::Human,
            Self::Agent => ResolvedPreset::Agent,
            Self::Auto => {
                if std::io::stdout().is_terminal() {
                    ResolvedPreset::Human
                } else {
                    ResolvedPreset::Agent
                }
            }
        }
    }
}

/// Output serialization format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Human or agent text view.
    Text,
    /// Single JSON `Response` envelope.
    Json,
    /// Newline-delimited JSON records.
    Jsonl,
}

/// Top-level `netloom` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Install or update the project-local Antigravity (AGY) plugin bundle.
    Agents(AgentsArgs),
    /// Apply an atomic batch of Circuit mutations from JSON (`--file` or `--stdin`).
    Batch(BatchArgs),
    /// Run deterministic Electrical Rules Check (ERC) against the Circuit.
    Check(CheckArgs),
    /// Progressive-discovery summary of the Circuit, optionally filtered by `--search`.
    Describe(DescribeArgs),
    /// Export deterministic KiCad 10 handoff artifacts (`.net`, `.kicad_sch`, JLCPCB BOM CSV).
    Export(ExportArgs),
    /// Initialize a new `<circuit>.circuit.yaml` and `<circuit>.symbols.kicad_sym` without overwriting existing files.
    Init(InitArgs),
    /// Start the stdio MCP server (`rmcp`) exposing the Netloom MCP tools.
    Mcp,
    /// Search the JLCPCB/LCSC SMD parts catalog and cache datasheets locally.
    Parts(PartsArgs),
    /// Execute a read-only SQL query against the derived `:memory:` SQLite projection.
    Query(QueryArgs),
    /// Manage persisted non-electrical Review Pins anchored to Circuit entities.
    ReviewPin(ReviewPinArgs),
    /// Persist any unsaved in-memory GUI edits to disk (no-op in headless mode).
    Save,
    /// Manage the flattened `<circuit>.symbols.kicad_sym` Symbol Definition lockfile.
    Symbol(SymbolArgs),
    /// Inspect or steer the live `netloom-gui` schematic viewport (state, focus, highlight, clear).
    Viewport(ViewportArgs),
}

/// Arguments for `netloom agents`.
#[derive(Debug, Args)]
pub struct AgentsArgs {
    /// Agent plugin management operation to execute.
    #[command(subcommand)]
    pub command: AgentsSubcommand,
}

/// Subcommands under `netloom agents`.
#[derive(Debug, Subcommand)]
pub enum AgentsSubcommand {
    /// Install or update the project-local Antigravity plugin under `<dir>/.agents/plugins/netloom/`.
    Install(AgentsInstallArgs),
}

/// Arguments for `netloom agents install`.
#[derive(Debug, Args)]
pub struct AgentsInstallArgs {
    /// Target project root directory (writes to `<dir>/.agents/plugins/netloom/`).
    #[arg(long, value_name = "PATH", default_value = ".")]
    pub dir: PathBuf,
}

/// Arguments for `netloom init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// Preserve pre-existing sibling files (`.symbols.kicad_sym`, `.layout.yaml`) when `<circuit>.circuit.yaml` is missing.
    #[arg(long)]
    pub adopt: bool,
}

/// Arguments for `netloom batch`.
#[derive(Debug, Args)]
pub struct BatchArgs {
    /// Path to a JSON file containing either an array of `BatchOp`s or `{ expected_revision, ops }`.
    #[arg(long, conflicts_with = "stdin")]
    pub file: Option<PathBuf>,

    /// Read the batch JSON payload from `stdin`.
    #[arg(long, conflicts_with = "file")]
    pub stdin: bool,

    /// Expected Circuit revision for optimistic concurrency (overrides payload `expected_revision`).
    #[arg(long)]
    pub expected_revision: Option<u64>,

    /// Persist immediately to disk after applying the batch in Live GUI IPC mode.
    #[arg(long)]
    pub save: bool,
}

/// Arguments for `netloom describe`.
#[derive(Debug, Args)]
pub struct DescribeArgs {
    /// Case-insensitive substring filter across Blocks, Components, Sourcing, and Nets.
    #[arg(long)]
    pub search: Option<String>,
}

/// Arguments for `netloom export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Export deterministic KiCad 10 netlist (`.net`, version E).
    #[arg(long)]
    pub net: bool,

    /// Export flattened KiCad 10 schematic (`.kicad_sch`).
    #[arg(long)]
    pub sch: bool,

    /// Export 4-column JLCPCB SMD assembly BOM CSV.
    #[arg(long)]
    pub bom: bool,

    /// Output directory for generated handoff artifacts (defaults to the Circuit's directory).
    #[arg(long = "out-dir")]
    pub out_dir: Option<PathBuf>,
}

/// Arguments for `netloom query`.
#[derive(Debug, Args)]
pub struct QueryArgs {
    /// Read-only SQL query (`SELECT`, `WITH`, `VALUES`, `EXPLAIN`) to run against the Circuit projection.
    pub sql: String,
}

/// Arguments for `netloom symbol`.
#[derive(Debug, Args)]
pub struct SymbolArgs {
    /// Symbol lockfile operation to execute.
    #[command(subcommand)]
    pub command: SymbolSubcommand,
}

/// Subcommands under `netloom symbol`.
#[derive(Debug, Subcommand)]
pub enum SymbolSubcommand {
    /// Refresh the flattened `<circuit>.symbols.kicad_sym` lockfile atomically.
    Refresh(SymbolRefreshArgs),
}

/// Arguments for `netloom symbol refresh`.
#[derive(Debug, Args)]
pub struct SymbolRefreshArgs {
    /// KiCad 10 symbol library directory containing `<LibName>.kicad_sym` files (repeatable).
    #[arg(long = "kicad-lib-dir")]
    pub kicad_lib_dirs: Vec<PathBuf>,

    /// Project-local `.kicad_sym` file to ingest (repeatable).
    #[arg(long = "local-sym")]
    pub local_sym_files: Vec<PathBuf>,

    /// Path to a JSON file containing a `CustomSymbolSpec` or array of `CustomSymbolSpec`s.
    #[arg(long = "custom-symbol-file")]
    pub custom_symbol_file: Option<PathBuf>,

    /// Explicit `symbol_id` (e.g., `Amplifier_Operational:TL074`) to lock (repeatable).
    #[arg(long = "symbol")]
    pub symbols: Vec<String>,

    /// Opt-in partial loading for external `.kicad_sym` libraries: skip unrelated malformed
    /// `(symbol ...)` entries and report structured diagnostics instead of failing the file.
    #[arg(long)]
    pub skip_malformed: bool,
}

/// Arguments for `netloom parts`.
#[derive(Debug, Args)]
pub struct PartsArgs {
    /// Catalog lookup or datasheet caching operation to execute.
    #[command(subcommand)]
    pub command: PartsSubcommand,
}

/// Subcommands under `netloom parts`.
#[derive(Debug, Subcommand)]
pub enum PartsSubcommand {
    /// Search the JLCPCB/LCSC SMD parts catalog.
    Search(PartsSearchArgs),
    /// Download and cache an LCSC datasheet PDF locally.
    Datasheet(PartsDatasheetArgs),
}

/// Arguments for `netloom parts search`.
#[derive(Debug, Args)]
pub struct PartsSearchArgs {
    /// Search query (e.g., `"TL074"`, `"10k 0603"`, `"C6972"`).
    pub query: String,

    /// Return only JLCPCB Basic SMD library parts.
    #[arg(long)]
    pub basic_only: bool,

    /// Maximum number of catalog matches to return.
    #[arg(long, default_value_t = crate::parts::DEFAULT_SEARCH_LIMIT)]
    pub limit: usize,
}

/// Arguments for `netloom parts datasheet`.
#[derive(Debug, Args)]
pub struct PartsDatasheetArgs {
    /// LCSC part number (e.g., `C6972`).
    pub lcsc_id: String,

    /// Directory where `<lcsc-id>.pdf` will be cached atomically.
    #[arg(long = "out-dir", default_value = "datasheets")]
    pub out_dir: PathBuf,
}

/// Diagnostic encoding format for `netloom check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiagnosticFormat {
    /// Compact human/agent text diagnostics (honoring `--output-preset` and `--output-format`).
    Compact,
    /// Structured JSON diagnostic report.
    Json,
}

/// Arguments for `netloom check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// ERC diagnostic presentation format (`compact` or `json`).
    #[arg(long = "diagnostic-format", value_enum, default_value_t = DiagnosticFormat::Compact)]
    pub diagnostic_format: DiagnosticFormat,
}

/// Semantic target kind for anchoring a Review Pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReviewTargetKindArg {
    /// Whole Circuit.
    Circuit,
    /// Functional Block.
    Block,
    /// Physical Component.
    Component,
    /// Component Unit.
    Unit,
    /// Component Pin.
    Pin,
    /// Electrical Net / Power Rail.
    Net,
}

/// Arguments for `netloom review-pin`.
#[derive(Debug, Args)]
pub struct ReviewPinArgs {
    /// Review Pin operation to execute.
    #[command(subcommand)]
    pub command: ReviewPinSubcommand,
}

/// Subcommands under `netloom review-pin`.
#[derive(Debug, Subcommand)]
pub enum ReviewPinSubcommand {
    /// Create a new Review Pin anchored to a Circuit target.
    Add(ReviewPinAddArgs),
    /// Append a reply message to an existing Review Pin thread.
    Reply(ReviewPinReplyArgs),
    /// Mark an existing Review Pin thread as resolved (or reopen it).
    Resolve(ReviewPinResolveArgs),
}

/// Arguments for `netloom review-pin add`.
#[derive(Debug, Args)]
pub struct ReviewPinAddArgs {
    /// Kind of semantic Circuit entity to anchor this Review Pin to.
    #[arg(long = "target-kind", value_enum)]
    pub target_kind: ReviewTargetKindArg,

    /// Target entity name, address, or UUID (required unless `--target-kind circuit`).
    #[arg(long)]
    pub target: Option<String>,

    /// Author of the initial message.
    #[arg(long, default_value = "human")]
    pub author: String,

    /// Initial discussion message body.
    #[arg(long)]
    pub body: String,

    /// Optional owner assigned to the Review Pin thread.
    #[arg(long)]
    pub owner: Option<String>,
}

/// Arguments for `netloom review-pin reply`.
#[derive(Debug, Args)]
pub struct ReviewPinReplyArgs {
    /// Review Pin ID (`rpn_...`).
    pub id: String,

    /// Author of the reply message.
    #[arg(long, default_value = "human")]
    pub author: String,

    /// Reply message body.
    #[arg(long)]
    pub body: String,
}

/// Arguments for `netloom review-pin resolve`.
#[derive(Debug, Args)]
pub struct ReviewPinResolveArgs {
    /// Review Pin ID (`rpn_...`).
    pub id: String,

    /// Reopen the Review Pin thread instead of resolving it.
    #[arg(long)]
    pub reopen: bool,

    /// Optional author for the resolution note.
    #[arg(long)]
    pub author: Option<String>,

    /// Optional note appended to the thread when resolving/reopening.
    #[arg(long)]
    pub note: Option<String>,
}

/// Arguments for `netloom viewport`.
#[derive(Debug, Args)]
pub struct ViewportArgs {
    /// Viewport inspection or steering operation to execute.
    #[command(subcommand)]
    pub command: ViewportSubcommand,
}

/// Subcommands under `netloom viewport`.
#[derive(Debug, Subcommand)]
pub enum ViewportSubcommand {
    /// Report live GUI selection, illuminated Net, highlights, active Block/drawer, camera bounds, and open Review Pin.
    State,
    /// Smoothly pan and zoom the live GUI camera to a target Component, Unit, Block, or Net.
    Focus(ViewportFocusArgs),
    /// Illuminate one or more target Components, Units, or Nets across the main canvas and corner minimap.
    Highlight(ViewportHighlightArgs),
    /// Clear all active viewport highlights across the main canvas and corner minimap.
    Clear,
}

/// Arguments for `netloom viewport focus`.
#[derive(Debug, Args)]
pub struct ViewportFocusArgs {
    /// Target Component, Unit, Block, or Net addressed by UUID or name (e.g., `U1`, `U1.1`, `input_preamp`, `PRE`).
    pub target: String,
}

/// Arguments for `netloom viewport highlight`.
#[derive(Debug, Args)]
pub struct ViewportHighlightArgs {
    /// One or more target Components, Units, or Nets addressed by UUID or name.
    #[arg(required = true, num_args = 1..)]
    pub targets: Vec<String>,
}
