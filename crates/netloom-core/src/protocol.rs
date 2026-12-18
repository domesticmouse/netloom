//! Uniform typed `Request` / `Response` command surface deriving `serde` and `schemars::JsonSchema`
//! (ADR-0004).

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::erc::ErcReport;
use crate::error::{CoreError, ErrorCode};
use crate::model::{AssemblyBucket, PinElectricalType, PowerRail, ReviewPin, Sourcing};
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
    },
    /// Persists dirty in-memory state to disk in Live GUI mode (no-op `already_saved` in headless mode).
    Save,
}

/// Wire envelope sent over the `AF_UNIX` NDJSON IPC socket for single-instance routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IpcEnvelope {
    /// Optional target board path (stem or `.circuit.yaml`) used to verify the running GUI
    /// owns the requested board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<PathBuf>,
    /// Typed core `Request` to execute.
    pub request: Request,
}

/// Wire request accepted by the `AF_UNIX` NDJSON IPC server (either a routed `IpcEnvelope`
/// or a bare `Request` for manual debugging via `nc -U` / `socat`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WireRequest {
    /// Routed envelope specifying an optional target board path.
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
                board: None,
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

/// Typed payload carried inside a successful `Response`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResponseData {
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
    }
}
