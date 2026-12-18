//! Clap argument definitions for the `netloom` CLI.

use std::io::IsTerminal;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Netloom CLI — layout-free circuit capture and KiCad 10 handoff toolkit.
#[derive(Debug, Parser)]
#[command(name = "netloom", version, about)]
pub struct Cli {
    /// Path to `<board>.circuit.yaml` or `<board>` stem.
    #[arg(long, global = true, default_value = "board.circuit.yaml")]
    pub board: PathBuf,

    /// Output preset controlling verbosity and formatting (`auto` detects TTY).
    #[arg(long, global = true, value_enum, default_value_t = OutputPreset::Auto)]
    pub output_preset: OutputPreset,

    /// Output encoding format.
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Text)]
    pub output_format: OutputFormat,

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
    /// Apply an atomic batch of Circuit mutations from JSON (`--file` or `--stdin`).
    Batch(BatchArgs),
    /// Progressive-discovery summary of the Circuit, optionally filtered by `--search`.
    Describe(DescribeArgs),
    /// Search the JLCPCB/LCSC SMD parts catalog and cache datasheets locally.
    Parts(PartsArgs),
    /// Execute a read-only SQL query against the derived `:memory:` SQLite projection.
    Query(QueryArgs),
    /// Manage the flattened `<board>.symbols.kicad_sym` Symbol Definition lockfile.
    Symbol(SymbolArgs),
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
}

/// Arguments for `netloom describe`.
#[derive(Debug, Args)]
pub struct DescribeArgs {
    /// Case-insensitive substring filter across Blocks, Components, Sourcing, and Nets.
    #[arg(long)]
    pub search: Option<String>,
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
    /// Refresh the flattened `<board>.symbols.kicad_sym` lockfile atomically.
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
