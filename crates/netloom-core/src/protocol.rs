//! Uniform typed `Request` / `Response` command surface deriving `serde` and `schemars::JsonSchema`
//! (ADR-0004).

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::erc::ErcReport;
use crate::error::{CoreError, ErrorCode};
use crate::model::{
    AssemblyBucket, PinElectricalType, PowerRail, ReviewPin, ReviewTarget, Sourcing,
};
use crate::symbol::{CustomSymbolSpec, SymbolRefreshReport};

/// Execution mode reported in every `ResponseMeta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Executed against a live `netloom-gui` instance over `AF_UNIX` IPC.
    Ipc,
    /// Executed directly against disk files under a sibling `.lock` file.
    Headless,
}

/// Standard metadata attached to every protocol response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResponseMeta {
    /// Execution path that handled the request.
    pub mode: ExecutionMode,
    /// Current revision of the Circuit after handling the request.
    pub revision: u64,
    /// Whether the document has unsaved in-memory changes (always `false` in headless mode).
    pub dirty: bool,
}

/// Structured error payload returned when `Response::ok` is `false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorPayload {
    /// Machine-readable error code (e.g., `CONFLICT`, `NOT_FOUND`, `VALIDATION`, `IO`).
    pub code: ErrorCode,
    /// Human- and agent-readable diagnostic message.
    pub message: String,
    /// For `CONFLICT` errors, the revision expected by the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    /// For `CONFLICT` errors, the actual current revision of the Circuit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_revision: Option<u64>,
}

impl From<&CoreError> for ErrorPayload {
    fn from(err: &CoreError) -> Self {
        match err {
            CoreError::Conflict { expected, actual } => Self {
                code: ErrorCode::Conflict,
                message: err.to_string(),
                expected_revision: Some(*expected),
                actual_revision: Some(*actual),
            },
            _ => Self {
                code: err.code(),
                message: err.to_string(),
                expected_revision: None,
                actual_revision: None,
            },
        }
    }
}

/// Specification for eagerly instantiating a Pin on a Unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PinSpec {
    /// Pin number (e.g., `"1"`, `"3"`, `"A1"`).
    pub number: String,
    /// Pin name (e.g., `"+"`, `"-"`, `"OUT"`, `"~"`).
    pub name: String,
    /// KiCad electrical type (defaults to `passive`).
    #[serde(default)]
    pub electrical_type: PinElectricalType,
}

/// Specification for eagerly instantiating a Unit (and all its Pins) on a Component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnitSpec {
    /// 1-based unit number.
    pub unit_number: u32,
    /// Optional human-readable unit suffix/label (e.g., `"A"`, `"E"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional Block name or UUID owning this Unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// Pins owned by this Unit.
    #[serde(default)]
    pub pins: Vec<PinSpec>,
}

/// A single atomic mutation operation inside a `Request::Batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOp {
    /// Creates a new Block.
    AddBlock {
        /// Unique block name.
        name: String,
        /// Optional parent Block name or UUID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_block: Option<String>,
        /// Optional description.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    /// Renames a Block by name or UUID, updating child Block parent links and Unit assignments.
    RenameBlock {
        /// Existing Block name or UUID.
        block: String,
        /// New unique Block name.
        new_name: String,
    },
    /// Removes a Block by name or UUID (unassigning its Units).
    RemoveBlock {
        /// Block name or UUID.
        block: String,
    },
    /// Instantiates a new Component, eagerly creating all of its Units and Pins.
    AddComponent {
        /// Unique reference designator (e.g., `"U1"`, `"R1"`).
        refdes: String,
        /// KiCad Symbol Definition library ID.
        symbol_id: String,
        /// Component value.
        value: String,
        /// Optional KiCad footprint ID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        footprint: Option<String>,
        /// Fabrication classification.
        assembly_bucket: AssemblyBucket,
        /// Multi-vendor sourcing metadata.
        #[serde(default)]
        sourcing: Sourcing,
        /// Units (and optional Pins/Block assignments) to eagerly instantiate on this Component.
        ///
        /// When omitted or empty (or when pins are empty), Units and Pins are eagerly populated
        /// from the locked Symbol Definition in `<board>.symbols.kicad_sym`.
        #[serde(default)]
        units: Vec<UnitSpec>,
    },
    /// Updates metadata or sourcing on an existing Component addressed by refdes or UUID.
    UpdateComponent {
        /// Component refdes or UUID.
        component: String,
        /// New unique reference designator, if renaming.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refdes: Option<String>,
        /// New value, if changing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        /// New footprint (`Some(Some(fp))` sets, `Some(None)` clears, `None` leaves unchanged).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        footprint: Option<Option<String>>,
        /// New Assembly Bucket, if changing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assembly_bucket: Option<AssemblyBucket>,
        /// Replacement Sourcing record, if changing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sourcing: Option<Sourcing>,
    },
    /// Removes a Component by refdes or UUID (marking anchored Review Pins as orphaned).
    RemoveComponent {
        /// Component refdes or UUID.
        component: String,
    },
    /// Assigns (or unassigns) a Unit to a Block using dual UUID-or-name addressing.
    AssignUnitBlock {
        /// Unit UUID (`unt_...`) or `<refdes_or_cmp_id>.<unit_number>` (e.g., `"U1.1"`).
        unit: String,
        /// Target Block name or UUID, or `None` to unassign from any Block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<String>,
    },
    /// Creates a new Net (optionally designated as a Power Rail).
    AddNet {
        /// Unique net name (e.g., `"PRE"`, `"+12V"`, `"GND"`).
        name: String,
        /// Optional net class.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        net_class: Option<String>,
        /// Present if this Net is a Power Rail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        power_rail: Option<PowerRail>,
    },
    /// Renames a Net by name or UUID, updating all connected Pins referencing it.
    RenameNet {
        /// Existing Net name or UUID.
        net: String,
        /// New unique Net name.
        new_name: String,
    },
    /// Removes a Net by name or UUID, resetting any connected Pins to floating.
    RemoveNet {
        /// Net name or UUID.
        net: String,
    },
    /// Connects a Pin (`<refdes_or_cmp_id>.<pin_number>`) to a Net (name or UUID).
    ConnectPin {
        /// Pin address (e.g., `"U1.3"` or `"cmp_01j....3"`).
        pin: String,
        /// Target Net name or UUID (e.g., `"PRE"` or `"net_01j..."`).
        net: String,
    },
    /// Disconnects a Pin, returning it to the floating state.
    DisconnectPin {
        /// Pin address (e.g., `"U1.3"`).
        pin: String,
    },
    /// Marks a Pin as explicitly No-Connect.
    SetPinNoConnect {
        /// Pin address (e.g., `"U1.2"`).
        pin: String,
    },
    /// Records a persisted ERC Waiver excusing a specific diagnostic with explicit rationale.
    AddErcWaiver {
        /// Canonical ERC rule identifier (e.g., `"floating_pin"`, `"undriven_power_rail"`).
        rule: String,
        /// Target entity address or identifier (e.g., `"U1.3"`, `"+12V"`, `"C1"`).
        target: String,
        /// Explicit human or agent rationale for waiving this diagnostic.
        rationale: String,
        /// Optional author who recorded the waiver.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
    },
    /// Removes a persisted ERC Waiver by ID (`wvr_...`).
    RemoveErcWaiver {
        /// ERC Waiver ID (`wvr_...`).
        waiver: String,
    },
}

const fn default_true() -> bool {
    true
}

/// Semantic target specification for anchoring a new Review Pin (accepts UUID or name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTargetSpec {
    /// Anchor to the whole Circuit.
    Circuit,
    /// Anchor to a Block by name or UUID.
    Block {
        /// Block name or UUID.
        target: String,
    },
    /// Anchor to a Component by refdes or UUID.
    Component {
        /// Component refdes or UUID.
        target: String,
    },
    /// Anchor to a Unit by UUID (`unt_...`) or `<refdes>.<unit_number>`.
    Unit {
        /// Unit address or UUID.
        target: String,
    },
    /// Anchor to a Pin by `<refdes_or_cmp_id>.<pin_number>`.
    Pin {
        /// Pin address (e.g., `"U1.3"`).
        target: String,
    },
    /// Anchor to a Net by name or UUID.
    Net {
        /// Net name or UUID.
        target: String,
    },
}

/// Collaboration action performed by `Request::ReviewPin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ReviewPinAction {
    /// Creates a new Review Pin anchored to a resolved semantic Circuit entity ID.
    Add {
        /// Semantic target to anchor this Review Pin to.
        target: ReviewTargetSpec,
        /// Author of the initial message (human or agent).
        author: String,
        /// Initial discussion message body.
        body: String,
        /// Optional human or agent owner responsible for the thread.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    /// Appends a reply message to an existing Review Pin thread.
    Reply {
        /// Review Pin ID (`rpn_...`).
        id: String,
        /// Author of the reply.
        author: String,
        /// Reply message body.
        body: String,
    },
    /// Marks an existing Review Pin thread as resolved (or reopened when `resolved == false`).
    Resolve {
        /// Review Pin ID (`rpn_...`).
        id: String,
        /// Whether to mark the thread resolved (`true`) or reopen it (`false`).
        #[serde(default = "default_true")]
        resolved: bool,
        /// Optional author for a resolution note.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        /// Optional resolution note appended to the thread.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// Top-level command/query request envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Request {
    /// Atomically applies a sequence of mutations with optional optimistic concurrency check.
    Batch {
        /// If present, must equal the Circuit's current revision or the batch fails with `CONFLICT`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
        /// Ordered operations to execute atomically.
        ops: Vec<BatchOp>,
        /// When `true`, persists the Circuit to disk in the same IPC request after applying the
        /// batch in Live GUI mode (no-op in headless mode, which always persists).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        save: bool,
    },
    /// Progressive-discovery summary of the Circuit, optionally filtered by a search term.
    Describe {
        /// Optional case-insensitive substring filter across Blocks, Components, Sourcing, and Nets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search: Option<String>,
    },
    /// Executes a read-only SQL query against the derived `:memory:` SQLite read projection.
    Query {
        /// Read-only SQL query string (`SELECT`, `WITH`, `VALUES`, `EXPLAIN`).
        sql: String,
    },
    /// Evaluates deterministic ERC rules against the Circuit on demand.
    Check,
    /// Creates, replies to, or resolves a persisted Review Pin thread.
    ReviewPin {
        /// Review Pin collaboration action to execute.
        #[serde(flatten)]
        action: ReviewPinAction,
    },
    /// Refreshes the flattened `<board>.symbols.kicad_sym` lockfile from KiCad libraries,
    /// project-local `.kicad_sym` files, and/or inline pin-only custom Symbol Definitions.
    SymbolRefresh {
        /// KiCad 10 symbol library directories containing `<LibName>.kicad_sym` files.
        #[serde(default)]
        kicad_lib_dirs: Vec<String>,
        /// Project-local `.kicad_sym` files (e.g., LCSC/EasyEDA-generated symbols).
        #[serde(default)]
        local_sym_files: Vec<String>,
        /// Inline pin-only custom Symbol Definitions to materialize into the lockfile.
        #[serde(default)]
        custom_symbols: Vec<CustomSymbolSpec>,
        /// Additional `symbol_id`s to lock beyond those already referenced by `Circuit`.
        #[serde(default)]
        requested_symbols: Vec<String>,
        /// Opt-in partial loading for external `.kicad_sym` libraries: skip unrelated malformed
        /// `(symbol ...)` entries and record structured diagnostics.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skip_malformed: bool,
    },
    /// Persists dirty in-memory state to disk in Live GUI mode (no-op `already_saved` in headless mode).
    Save,
    /// Exports deterministic KiCad 10 handoff artifacts (`.net`, `.kicad_sch`, JLCPCB BOM CSV).
    Export {
        /// Export deterministic KiCad 10 netlist (`.net`, version E).
        #[serde(default)]
        net: bool,
        /// Export flattened KiCad 10 schematic (`.kicad_sch`).
        #[serde(default)]
        sch: bool,
        /// Export 4-column JLCPCB SMD assembly BOM CSV.
        #[serde(default)]
        bom: bool,
        /// Optional output directory for generated handoff artifacts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out_dir: Option<String>,
    },
    /// Reads the live GUI viewport state (selection, illuminated Net, highlights, active Block/drawer,
    /// camera bounds, and open Review Pin). Returns `{ status: "gui_not_running" }` in headless mode.
    ViewportState,
    /// Smoothly pans and zooms the live GUI camera to a target Component, Unit, Block, or Net
    /// addressed by UUID or name. Returns `{ status: "gui_not_running" }` in headless mode.
    ViewportFocus {
        /// Target Component, Unit, Block, or Net addressed by UUID or name.
        target: String,
    },
    /// Illuminates one or more target Components, Units, or Nets across both the main schematic canvas
    /// and the corner minimap, or clears active highlights. Returns `{ status: "gui_not_running" }`
    /// in headless mode.
    ViewportHighlight {
        /// One or more target Components, Units, or Nets addressed by UUID or name.
        #[serde(default)]
        targets: Vec<String>,
        /// When `true`, clears all active viewport highlights (also cleared when `targets` is empty).
        #[serde(default)]
        clear: bool,
    },
}

/// Wire envelope sent over the `AF_UNIX` NDJSON IPC socket for single-instance routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IpcEnvelope {
    /// Optional target Circuit path (stem or `.circuit.yaml`) used to verify the running GUI
    /// owns the requested Circuit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit: Option<PathBuf>,
    /// Typed core `Request` to execute.
    pub request: Request,
}

/// Wire request accepted by the `AF_UNIX` NDJSON IPC server (either a routed `IpcEnvelope`
/// or a bare `Request` for manual debugging via `nc -U` / `socat`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WireRequest {
    /// Routed envelope specifying an optional target Circuit path.
    Envelope(IpcEnvelope),
    /// Bare `Request` routed directly to the active GUI document.
    Bare(Request),
}

impl WireRequest {
    /// Converts this wire frame into a normalized `IpcEnvelope`.
    pub fn into_envelope(self) -> IpcEnvelope {
        match self {
            Self::Envelope(env) => env,
            Self::Bare(request) => IpcEnvelope {
                circuit: None,
                request,
            },
        }
    }
}

/// Result payload returned by `Request::Save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveResult {
    /// `true` if one or more dirty files were written atomically to disk.
    pub saved: bool,
    /// `true` when there were no unsaved changes (always `true` in headless mode).
    pub already_saved: bool,
    /// Filenames persisted to disk during this save operation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_files: Vec<String>,
}

/// Payload returned on a successful `Request::Batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchResult {
    /// Number of operations applied in this batch.
    pub applied_ops: usize,
    /// New Circuit revision after applying the batch.
    pub revision: u64,
}

/// High-level counts for a Circuit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescribeSummary {
    /// Total Block count.
    pub blocks: usize,
    /// Total Component count.
    pub components: usize,
    /// Total Unit count across all Components.
    pub units: usize,
    /// Total Pin count across all Units.
    pub pins: usize,
    /// Total Net count (including Power Rails).
    pub nets: usize,
    /// Count of Nets designated as Power Rails.
    pub power_rails: usize,
    /// Total ERC Waiver count.
    pub erc_waivers: usize,
    /// Total Review Pin count.
    pub review_pins: usize,
}

/// Compact summary of a Block for `describe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlockSummary {
    /// Block ID.
    pub id: String,
    /// Block name.
    pub name: String,
    /// Optional parent Block name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_block: Option<String>,
    /// Optional description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Assigned units in `<refdes>.<unit_number>` form.
    pub units: Vec<String>,
}

/// Compact summary of a Unit inside `ComponentSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnitSummary {
    /// Unit ID.
    pub id: String,
    /// 1-based unit number.
    pub unit_number: u32,
    /// Optional unit suffix/name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Owning Block name, if assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// Total Pins on this Unit.
    pub pin_count: usize,
    /// Connected Pins on this Unit.
    pub connected_pins: usize,
    /// Floating Pins on this Unit.
    pub floating_pins: usize,
    /// Explicitly No-Connect Pins on this Unit.
    pub no_connect_pins: usize,
}

/// Compact summary of a Component for `describe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentSummary {
    /// Component ID.
    pub id: String,
    /// Reference designator.
    pub refdes: String,
    /// Component value.
    pub value: String,
    /// KiCad symbol library ID.
    pub symbol_id: String,
    /// Optional footprint ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<String>,
    /// Assembly Bucket.
    pub assembly_bucket: AssemblyBucket,
    /// Multi-vendor sourcing record.
    #[serde(default, skip_serializing_if = "Sourcing::is_empty")]
    pub sourcing: Sourcing,
    /// Units owned by this Component.
    pub units: Vec<UnitSummary>,
}

/// Compact summary of a Net for `describe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetSummary {
    /// Net ID.
    pub id: String,
    /// Net name.
    pub name: String,
    /// Optional net class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_class: Option<String>,
    /// Power Rail metadata, if this Net is a Power Rail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_rail: Option<PowerRail>,
    /// Connected pin addresses in `<refdes>.<pin_number>` form.
    pub pins: Vec<String>,
}

/// Progressive-discovery result returned by `Request::Describe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DescribeResult {
    /// Circuit name.
    pub circuit_name: String,
    /// Current Circuit revision.
    pub revision: u64,
    /// Search filter applied, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// Circuit-wide totals (unfiltered).
    pub summary: DescribeSummary,
    /// Matching Blocks.
    pub blocks: Vec<BlockSummary>,
    /// Matching Components.
    pub components: Vec<ComponentSummary>,
    /// Matching Nets.
    pub nets: Vec<NetSummary>,
    /// Matching Review Pins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_pins: Vec<ReviewPin>,
}

/// A typed scalar value returned in a SQL query result cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum QueryValue {
    /// SQL `NULL`.
    Null,
    /// SQL `INTEGER` (64-bit signed).
    Integer(i64),
    /// SQL `REAL` (64-bit IEEE 754 float).
    Real(f64),
    /// SQL `TEXT` (UTF-8 string).
    Text(String),
    /// SQL `BLOB` (raw bytes).
    Blob(Vec<u8>),
}

/// Result payload returned by `Request::Query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QueryResult {
    /// Column names in result order.
    pub columns: Vec<String>,
    /// Result rows, each containing `columns.len()` values.
    pub rows: Vec<Vec<QueryValue>>,
    /// Total number of rows returned.
    pub row_count: usize,
}

/// JLCPCB SMT library tier classification for a catalog part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PartsLibraryClass {
    /// JLCPCB Basic SMD library part (no extended feeder fee).
    Basic,
    /// JLCPCB Preferred Extended SMD library part.
    PreferredExtended,
    /// JLCPCB Extended SMD library part.
    Extended,
}

impl PartsLibraryClass {
    /// Returns the canonical `snake_case` label for this library class.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::PreferredExtended => "preferred_extended",
            Self::Extended => "extended",
        }
    }

    /// Maps this JLCPCB library class to its corresponding Netloom `AssemblyBucket`.
    pub const fn assembly_bucket(self) -> AssemblyBucket {
        match self {
            Self::Basic => AssemblyBucket::BasicSmd,
            Self::PreferredExtended | Self::Extended => AssemblyBucket::ExtendedSmd,
        }
    }
}

impl std::fmt::Display for PartsLibraryClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single JLCPCB/LCSC SMD catalog match returned by `parts search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PartCatalogMatch {
    /// LCSC part number (e.g., `"C6972"`).
    pub lcsc: String,
    /// Manufacturer part number (MPN), when reported by the catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mpn: Option<String>,
    /// Component manufacturer / brand name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    /// SMD package / footprint description (e.g., `"0603"`, `"SOIC-14"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// JLCPCB library tier (`basic`, `preferred_extended`, or `extended`).
    pub library_class: PartsLibraryClass,
    /// Corresponding Netloom `AssemblyBucket` (`basic_smd` or `extended_smd`).
    pub assembly_bucket: AssemblyBucket,
    /// Available JLCPCB/LCSC stock count.
    pub stock: i64,
    /// Lowest-tier unit price in USD, when reported by the catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_price_usd: Option<f64>,
    /// Direct PDF datasheet URL, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet_url: Option<String>,
    /// LCSC product page URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_url: Option<String>,
    /// Human-readable part description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Result payload returned by `netloom parts search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PartsSearchResult {
    /// Search query submitted to the catalog.
    pub query: String,
    /// Upstream catalog provider that answered (`"jlcpcb"` or `"jlcsearch"`).
    pub provider: String,
    /// Whether results were filtered to JLCPCB Basic parts only.
    pub basic_only: bool,
    /// Maximum number of matches requested.
    pub limit: usize,
    /// Matching SMD catalog entries.
    pub matches: Vec<PartCatalogMatch>,
}

/// Result payload returned by `netloom parts datasheet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartsDatasheetResult {
    /// Normalized LCSC part number (e.g., `"C6972"`).
    pub lcsc: String,
    /// Local path to the cached datasheet PDF (suitable for `sourcing.datasheet_path`).
    pub datasheet_path: String,
    /// Source datasheet URL fetched from LCSC, if fetched during this invocation.
    pub datasheet_url: Option<String>,
    /// `true` when an existing valid local PDF was reused without hitting the network.
    pub cached: bool,
}

/// Execution status for viewport operations (`ok` in Live GUI mode, `gui_not_running` in headless mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewportStatus {
    /// Live `netloom-gui` handled the viewport operation.
    Ok,
    /// No matching `netloom-gui` instance is running; non-fatal headless response.
    GuiNotRunning,
}

impl ViewportStatus {
    /// Returns the canonical `snake_case` label for this viewport status.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::GuiNotRunning => "gui_not_running",
        }
    }
}

impl std::fmt::Display for ViewportStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Kind of Circuit entity targeted by `viewport_focus` or `viewport_highlight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewportTargetKind {
    /// Physical Component (resolved by `Component::id` or `Component::refdes`).
    Component,
    /// Component Unit (resolved by `Unit::id` or `<refdes_or_cmp_id>.<unit_number>`).
    Unit,
    /// Functional Block (resolved by `Block::id` or `Block::name`).
    Block,
    /// Electrical Net or Power Rail (resolved by `Net::id` or `Net::name`).
    Net,
}

impl ViewportTargetKind {
    /// Returns the canonical `snake_case` label for this target kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Unit => "unit",
            Self::Block => "block",
            Self::Net => "net",
        }
    }
}

impl std::fmt::Display for ViewportTargetKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical resolved viewport target carrying both stable UUID and human-readable label.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedViewportTarget {
    /// Kind of entity resolved.
    pub kind: ViewportTargetKind,
    /// Stable entity UUID (`cmp_...`, `unt_...`, `blk_...`, `net_...`).
    pub id: String,
    /// Human-readable canonical label (e.g., `"U1"`, `"U1.1"`, `"input_preamp"`, `"PRE"`).
    pub label: String,
}

/// Visible world-space 2D camera viewport bounds (in millimeters, Y-down) and zoom level.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewportCameraBounds {
    /// Left visible world X coordinate (mm).
    pub min_x: f64,
    /// Top visible world Y coordinate (mm).
    pub min_y: f64,
    /// Right visible world X coordinate (mm).
    pub max_x: f64,
    /// Bottom visible world Y coordinate (mm).
    pub max_y: f64,
    /// Current camera zoom in pixels per millimeter.
    pub zoom: f64,
}

/// Active slide-over overlay drawer reported in `viewport_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewportDrawer {
    /// Slide-over ERC Diagnostics and Waivers drawer.
    Erc,
    /// Slide-over Review Pins drawer.
    ReviewPins,
}

impl ViewportDrawer {
    /// Returns the canonical `snake_case` label for this drawer.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Erc => "erc",
            Self::ReviewPins => "review_pins",
        }
    }
}

impl std::fmt::Display for ViewportDrawer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Selected Component summary reported in `viewport_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedComponentInfo {
    /// Stable Component ID (`cmp_...`).
    pub id: String,
    /// Reference designator (e.g., `"U1"`).
    pub refdes: String,
    /// Component value (e.g., `"TL074"`).
    pub value: String,
}

/// Selected Unit summary reported in `viewport_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedUnitInfo {
    /// Stable Unit ID (`unt_...`).
    pub id: String,
    /// Owning Component ID (`cmp_...`).
    pub component_id: String,
    /// Owning Component reference designator (e.g., `"U1"`).
    pub refdes: String,
    /// 1-based unit number.
    pub unit_number: u32,
    /// Human-readable display designator (e.g., `"U1A"` or `"R1"`).
    pub display_refdes: String,
    /// Owning Block name, if assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
}

/// Selected Pin summary reported in `viewport_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedPinInfo {
    /// Owning Unit ID (`unt_...`).
    pub unit_id: String,
    /// Owning Component ID (`cmp_...`).
    pub component_id: String,
    /// Owning Component reference designator (e.g., `"U1"`).
    pub refdes: String,
    /// Pin number string (e.g., `"3"`).
    pub pin_number: String,
    /// Pin name string (e.g., `"+"`).
    pub pin_name: String,
    /// Connected Net name, if attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<String>,
}

/// Active Block summary reported in `viewport_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveBlockInfo {
    /// Stable Block ID (`blk_...`).
    pub id: String,
    /// Block name (e.g., `"input_preamp"`).
    pub name: String,
}

/// Open Review Pin summary reported in `viewport_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenReviewPinInfo {
    /// Review Pin ID (`rpn_...`).
    pub id: String,
    /// Semantic anchor target of the Review Pin.
    pub target: ReviewTarget,
    /// Whether the Review Pin thread is resolved.
    pub resolved: bool,
    /// Whether the Review Pin's target was deleted.
    pub orphaned: bool,
}

/// Result payload returned by `Request::ViewportState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewportStateResult {
    /// `"ok"` in Live GUI mode, or `"gui_not_running"` in headless mode.
    pub status: ViewportStatus,
    /// Primary selected Component, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_component: Option<SelectedComponentInfo>,
    /// Selected Units (sorted deterministically).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_units: Vec<SelectedUnitInfo>,
    /// Directly selected Pin, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_pin: Option<SelectedPinInfo>,
    /// Currently illuminated Net name (from click-to-illuminate or pin selection), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub illuminated_net: Option<String>,
    /// Active targets illuminated via `viewport_highlight` across canvas and corner minimap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlighted_targets: Vec<ResolvedViewportTarget>,
    /// Active Block inferred from selection or focus, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_block: Option<ActiveBlockInfo>,
    /// Currently open slide-over overlay drawer (`erc` or `review_pins`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_drawer: Option<ViewportDrawer>,
    /// Visible world-space camera bounds and zoom level, when live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<ViewportCameraBounds>,
    /// Open Review Pin thread in the Review Pins drawer, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_review_pin: Option<OpenReviewPinInfo>,
}

impl ViewportStateResult {
    /// Constructs the non-fatal headless `{ status: "gui_not_running" }` payload.
    pub const fn gui_not_running() -> Self {
        Self {
            status: ViewportStatus::GuiNotRunning,
            selected_component: None,
            selected_units: Vec::new(),
            selected_pin: None,
            illuminated_net: None,
            highlighted_targets: Vec::new(),
            active_block: None,
            active_drawer: None,
            camera: None,
            open_review_pin: None,
        }
    }
}

/// Result payload returned by `Request::ViewportFocus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewportFocusResult {
    /// `"ok"` in Live GUI mode, or `"gui_not_running"` in headless mode.
    pub status: ViewportStatus,
    /// Resolved target that the camera focused on, when live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ResolvedViewportTarget>,
    /// Updated visible world-space camera bounds after focusing, when live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<ViewportCameraBounds>,
}

impl ViewportFocusResult {
    /// Constructs the non-fatal headless `{ status: "gui_not_running" }` payload.
    pub const fn gui_not_running() -> Self {
        Self {
            status: ViewportStatus::GuiNotRunning,
            target: None,
            camera: None,
        }
    }
}

/// Result payload returned by `Request::ViewportHighlight`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewportHighlightResult {
    /// `"ok"` in Live GUI mode, or `"gui_not_running"` in headless mode.
    pub status: ViewportStatus,
    /// `true` when highlights were cleared (`clear: true` or empty `targets`).
    #[serde(default)]
    pub cleared: bool,
    /// Resolved targets currently illuminated across canvas and corner minimap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<ResolvedViewportTarget>,
}

impl ViewportHighlightResult {
    /// Constructs the non-fatal headless `{ status: "gui_not_running" }` payload.
    pub const fn gui_not_running() -> Self {
        Self {
            status: ViewportStatus::GuiNotRunning,
            cleared: false,
            targets: Vec::new(),
        }
    }
}

/// Kind of KiCad 10 handoff artifact produced by `Request::Export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportArtifactKind {
    /// Deterministic KiCad 10 S-expression netlist (`.net`, version E).
    Netlist,
    /// Flattened KiCad 10 schematic (`.kicad_sch`).
    Schematic,
    /// 4-column JLCPCB SMD assembly BOM CSV.
    JlcpcbBom,
}

impl ExportArtifactKind {
    /// Returns the canonical `snake_case` label for this artifact kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Netlist => "netlist",
            Self::Schematic => "schematic",
            Self::JlcpcbBom => "jlcpcb_bom",
        }
    }
}

impl std::fmt::Display for ExportArtifactKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata for a single generated handoff artifact file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportedArtifact {
    /// Artifact kind (`netlist`, `schematic`, or `jlcpcb_bom`).
    pub kind: ExportArtifactKind,
    /// Path where the artifact was written atomically.
    pub path: String,
    /// Size of the written artifact in bytes.
    pub bytes: usize,
}

/// Result payload returned by `Request::Export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportResult {
    /// Directory where handoff artifacts were written.
    pub out_dir: String,
    /// Generated handoff artifacts in deterministic order.
    pub artifacts: Vec<ExportedArtifact>,
    /// Total physical Components emitted in `.net` (present when `.net` was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netlist_components: Option<usize>,
    /// Total connected Nets emitted in `.net` (present when `.net` was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netlist_nets: Option<usize>,
    /// Total physical Component Units placed in `.kicad_sch` (present when `.kicad_sch` was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schematic_units: Option<usize>,
    /// Total isolated `power:PWR_FLAG` symbols emitted in `.kicad_sch` (present when `.kicad_sch` was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schematic_pwr_flags: Option<usize>,
    /// Total explicit `no_connect` markers emitted in `.kicad_sch` (present when `.kicad_sch` was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schematic_no_connects: Option<usize>,
    /// Unique grouped SMD BOM rows emitted in JLCPCB BOM CSV (present when BOM was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bom_rows: Option<usize>,
    /// Total SMD placements represented in JLCPCB BOM CSV (present when BOM was exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bom_placements: Option<usize>,
}

/// Result payload for `netloom init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InitResult {
    /// Derived Circuit name (filename stem).
    pub name: String,
    /// Resolved path to `<circuit>.circuit.yaml`.
    pub circuit_yaml: String,
    /// Resolved path to `<circuit>.symbols.kicad_sym`.
    pub symbols_kicad_sym: String,
    /// Whether `<circuit>.symbols.kicad_sym` was newly created (`false` if adopted).
    pub created_symbols: bool,
    /// Pre-existing sibling files preserved when `--adopt` was passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adopted_siblings: Vec<String>,
}

/// Typed payload carried inside a successful `Response`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResponseData {
    /// Result of `netloom init`.
    Init(InitResult),
    /// Result of `Request::Batch`.
    Batch(BatchResult),
    /// Result of `Request::Describe`.
    Describe(DescribeResult),
    /// Result of `Request::Query`.
    Query(QueryResult),
    /// Result of `Request::Check`.
    Check(ErcReport),
    /// Result of `Request::ReviewPin`.
    ReviewPin(ReviewPin),
    /// Result of `Request::SymbolRefresh`.
    SymbolRefresh(SymbolRefreshReport),
    /// Result of `netloom parts search`.
    PartsSearch(PartsSearchResult),
    /// Result of `netloom parts datasheet`.
    PartsDatasheet(PartsDatasheetResult),
    /// Result of `Request::Save`.
    Save(SaveResult),
    /// Result of `Request::Export`.
    Export(ExportResult),
    /// Result of `Request::ViewportState`.
    ViewportState(Box<ViewportStateResult>),
    /// Result of `Request::ViewportFocus`.
    ViewportFocus(ViewportFocusResult),
    /// Result of `Request::ViewportHighlight`.
    ViewportHighlight(ViewportHighlightResult),
}

/// Uniform protocol response envelope returned by every command and query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    /// Whether the request succeeded.
    pub ok: bool,
    /// Execution mode, revision, and dirty-state metadata.
    pub meta: ResponseMeta,
    /// Present when `ok == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ResponseData>,
    /// Present when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
}

impl Response {
    /// Constructs a successful `Response`.
    pub const fn success(meta: ResponseMeta, data: ResponseData) -> Self {
        Self {
            ok: true,
            meta,
            data: Some(data),
            error: None,
        }
    }

    /// Constructs a structured error `Response` from a `CoreError`.
    pub fn failure(meta: ResponseMeta, err: &CoreError) -> Self {
        Self::failure_payload(meta, ErrorPayload::from(err))
    }

    /// Constructs a structured error `Response` directly from an `ErrorPayload`.
    pub const fn failure_payload(meta: ResponseMeta, error: ErrorPayload) -> Self {
        Self {
            ok: false,
            meta,
            data: None,
            error: Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_defaults_conflict_payload_and_parts_library_class_as_str() {
        let action: ReviewPinAction =
            serde_json::from_str(r#"{"action":"resolve","id":"rpn_1"}"#).unwrap();
        match action {
            ReviewPinAction::Resolve { resolved, .. } => assert!(resolved),
            other => panic!("expected Resolve, got {other:?}"),
        }

        let payload = ErrorPayload::from(&CoreError::Conflict {
            expected: 1,
            actual: 2,
        });
        assert_eq!(payload.code, ErrorCode::Conflict);
        assert_eq!(payload.expected_revision, Some(1));
        assert_eq!(payload.actual_revision, Some(2));

        assert_eq!(PartsLibraryClass::Basic.as_str(), "basic");
        assert_eq!(
            PartsLibraryClass::PreferredExtended.as_str(),
            "preferred_extended"
        );
        assert_eq!(PartsLibraryClass::Extended.as_str(), "extended");

        assert_eq!(ViewportStatus::Ok.as_str(), "ok");
        assert_eq!(ViewportStatus::GuiNotRunning.as_str(), "gui_not_running");
        assert_eq!(ViewportTargetKind::Component.as_str(), "component");
        assert_eq!(ViewportTargetKind::Unit.as_str(), "unit");
        assert_eq!(ViewportTargetKind::Block.as_str(), "block");
        assert_eq!(ViewportTargetKind::Net.as_str(), "net");
        assert_eq!(ViewportDrawer::Erc.as_str(), "erc");
        assert_eq!(ViewportDrawer::ReviewPins.as_str(), "review_pins");
        assert_eq!(ExportArtifactKind::Netlist.as_str(), "netlist");
        assert_eq!(ExportArtifactKind::Schematic.as_str(), "schematic");
        assert_eq!(ExportArtifactKind::JlcpcbBom.as_str(), "jlcpcb_bom");

        let state_headless = ViewportStateResult::gui_not_running();
        let state_val = serde_json::to_value(&state_headless).unwrap();
        assert_eq!(state_val["status"], "gui_not_running");

        let focus_headless = ViewportFocusResult::gui_not_running();
        let focus_val = serde_json::to_value(&focus_headless).unwrap();
        assert_eq!(focus_val["status"], "gui_not_running");

        let highlight_headless = ViewportHighlightResult::gui_not_running();
        let highlight_val = serde_json::to_value(&highlight_headless).unwrap();
        assert_eq!(highlight_val["status"], "gui_not_running");
        assert_eq!(highlight_val["cleared"], false);

        // Verify schemars schema generation covers the new viewport Request/Response variants.
        let req_schema = serde_json::to_string(&schemars::schema_for!(Request)).unwrap();
        assert!(req_schema.contains("viewport_state"));
        assert!(req_schema.contains("viewport_focus"));
        assert!(req_schema.contains("viewport_highlight"));
        assert!(req_schema.contains("export"));

        let resp_schema = serde_json::to_string(&schemars::schema_for!(Response)).unwrap();
        assert!(resp_schema.contains("viewport_state"));
        assert!(resp_schema.contains("viewport_focus"));
        assert!(resp_schema.contains("viewport_highlight"));
        assert!(resp_schema.contains("export"));
        assert!(req_schema.contains("skip_malformed"));
        assert!(resp_schema.contains("diagnostics"));
    }

    #[test]
    fn symbol_refresh_request_defaults_and_omits_skip_malformed_when_false() {
        let req: Request = serde_json::from_str(r#"{"command":"symbol_refresh"}"#).unwrap();
        assert!(matches!(
            req,
            Request::SymbolRefresh {
                skip_malformed: false,
                ..
            }
        ));
        let serialized = serde_json::to_value(&req).unwrap();
        assert!(serialized.get("skip_malformed").is_none());

        let opt_in: Request =
            serde_json::from_str(r#"{"command":"symbol_refresh","skip_malformed":true}"#).unwrap();
        assert!(matches!(
            opt_in,
            Request::SymbolRefresh {
                skip_malformed: true,
                ..
            }
        ));
    }
}
