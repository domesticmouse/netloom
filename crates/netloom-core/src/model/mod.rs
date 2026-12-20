//! Layout-free Circuit domain model following ADR-0001 and ADR-0002.

pub mod layout;

pub use layout::{LAYOUT_SCHEMA_VERSION, Point2D, SheetLayout, UnitPlacement, WireHint};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::id::new_id;

/// Current schema version for `<board>.circuit.yaml`.
pub const CIRCUIT_SCHEMA_VERSION: u32 = 1;

const fn default_circuit_schema_version() -> u32 {
    CIRCUIT_SCHEMA_VERSION
}

/// The complete layout-free electrical design for a board.
///
/// Owns all **Blocks**, **Components** (which eagerly own their **Units** and **Pins**),
/// **Nets** / **Power Rails**, **ERC Waivers**, and **Review Pins**.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Circuit {
    /// Schema version for `<board>.circuit.yaml`.
    #[serde(default = "default_circuit_schema_version")]
    pub schema_version: u32,
    /// Human-readable circuit name.
    pub name: String,
    /// Monotonically increasing revision counter for optimistic concurrency.
    #[serde(default)]
    pub revision: u64,
    /// Named functional groupings (Blocks) that organize Units by role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
    /// Physical electronic Components instantiated in this Circuit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
    /// Named electrical connections (Nets and Power Rails) joining Pins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nets: Vec<Net>,
    /// Persisted ERC Waivers excusing specific diagnostics with explicit rationale.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub erc_waivers: Vec<ErcWaiver>,
    /// Persisted non-electrical Review Pins anchored to Circuit entities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_pins: Vec<ReviewPin>,
}

impl Circuit {
    /// Creates a new empty layout-free Circuit at revision 0.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            schema_version: CIRCUIT_SCHEMA_VERSION,
            name: name.into(),
            revision: 0,
            blocks: Vec::new(),
            components: Vec::new(),
            nets: Vec::new(),
            erc_waivers: Vec::new(),
            review_pins: Vec::new(),
        }
    }
}

/// A named functional grouping within a Circuit that organizes Units by role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Block {
    /// Stable unique identifier (`blk_...`).
    pub id: String,
    /// Unique block name (e.g., `power_supply`, `input_preamp`).
    pub name: String,
    /// Optional parent Block name for nested hierarchy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_block: Option<String>,
    /// Optional human-readable description of the functional stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl Block {
    /// Creates a new Block with a generated `blk_` ID.
    pub fn new(
        name: impl Into<String>,
        parent_block: Option<&str>,
        description: Option<&str>,
    ) -> Self {
        Self {
            id: new_id("blk"),
            name: name.into(),
            parent_block: parent_block.map(str::to_owned),
            description: description.map(str::to_owned),
        }
    }
}

/// One of four fabrication classifications for a Component.
///
/// Serves as the single source of truth for KiCad fabrication flags and BOM filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssemblyBucket {
    /// JLCPCB basic SMD library part (included in SMD BOM).
    BasicSmd,
    /// JLCPCB extended SMD library part (included in SMD BOM).
    ExtendedSmd,
    /// Manually sourced through-hole or off-board part (excluded from SMD BOM).
    ManualTht,
    /// Do Not Populate (excluded from BOM and marked `dnp` in KiCad).
    Dnp,
}

impl AssemblyBucket {
    /// Returns the canonical `snake_case` label for this Assembly Bucket.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BasicSmd => "basic_smd",
            Self::ExtendedSmd => "extended_smd",
            Self::ManualTht => "manual_tht",
            Self::Dnp => "dnp",
        }
    }
}

impl std::fmt::Display for AssemblyBucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Multi-vendor sourcing metadata for a Component (LCSC/JLCPCB SMD or manual THT vendors).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sourcing {
    /// Optional LCSC part number (e.g., `C6972`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lcsc: Option<String>,
    /// Manufacturer part number (e.g., `TL074CDR`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mpn: Option<String>,
    /// Component manufacturer (e.g., `Texas Instruments`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    /// Supplier or vendor name (e.g., `LCSC`, `Tayda`, `StewMac`, `Mouser`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// Vendor-specific SKU or catalog number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_sku: Option<String>,
    /// Product page URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_url: Option<String>,
    /// Upstream datasheet URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet_url: Option<String>,
    /// Workspace-relative path to cached local datasheet PDF (e.g., `datasheets/C6972.pdf`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet_path: Option<String>,
    /// Free-form engineering or pinout notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl Sourcing {
    /// Returns `true` if all sourcing fields are `None`.
    pub const fn is_empty(&self) -> bool {
        self.lcsc.is_none()
            && self.mpn.is_none()
            && self.manufacturer.is_none()
            && self.vendor.is_none()
            && self.vendor_sku.is_none()
            && self.product_url.is_none()
            && self.datasheet_url.is_none()
            && self.datasheet_path.is_none()
            && self.notes.is_none()
    }
}

/// A single physical electronic item instantiated in a Circuit.
///
/// Eagerly owns all of its Units (and their Pins) per ADR-0002.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Component {
    /// Stable unique identifier (`cmp_...`).
    pub id: String,
    /// Unique reference designator (e.g., `U1`, `R1`, `C1`).
    pub refdes: String,
    /// KiCad Symbol Definition library ID (e.g., `Amplifier_Operational:TL074`).
    pub symbol_id: String,
    /// Component value (e.g., `TL074`, `10k`, `100nF`).
    pub value: String,
    /// Optional KiCad footprint ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<String>,
    /// Fabrication classification driving KiCad attributes and BOM filtering.
    pub assembly_bucket: AssemblyBucket,
    /// Multi-vendor sourcing record.
    #[serde(default, skip_serializing_if = "Sourcing::is_empty")]
    pub sourcing: Sourcing,
    /// All Units eagerly instantiated for this Component.
    pub units: Vec<Unit>,
}

impl Component {
    /// Creates a new Component with a generated `cmp_` ID, eagerly owning all supplied Units.
    pub fn new(
        refdes: impl Into<String>,
        symbol_id: impl Into<String>,
        value: impl Into<String>,
        footprint: Option<&str>,
        assembly_bucket: AssemblyBucket,
        sourcing: Sourcing,
        units: Vec<Unit>,
    ) -> Self {
        Self {
            id: new_id("cmp"),
            refdes: refdes.into(),
            symbol_id: symbol_id.into(),
            value: value.into(),
            footprint: footprint.map(str::to_owned),
            assembly_bucket,
            sourcing,
            units,
        }
    }
}

/// One functional sub-element of a Component (e.g., op-amp unit A or power unit E).
///
/// Belongs to at most one Block and owns a subset of the Component's Pins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Unit {
    /// Stable unique identifier (`unt_...`).
    pub id: String,
    /// 1-based unit number matching KiCad symbol unit numbering.
    pub unit_number: u32,
    /// Optional human-readable unit suffix or label (e.g., `A`, `E`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Name of the Block owning this Unit, if assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// All Pins belonging to this Unit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<Pin>,
}

impl Unit {
    /// Creates a new Unit with a generated `unt_` ID.
    pub fn new(unit_number: u32, name: Option<&str>, block: Option<&str>, pins: Vec<Pin>) -> Self {
        Self {
            id: new_id("unt"),
            unit_number,
            name: name.map(str::to_owned),
            block: block.map(str::to_owned),
            pins,
        }
    }
}

/// KiCad-compatible electrical type of a Pin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PinElectricalType {
    /// Signal input pin.
    Input,
    /// Signal output pin.
    Output,
    /// Bidirectional signal pin.
    Bidirectional,
    /// Tri-state output pin.
    TriState,
    /// Passive pin (resistors, capacitors, connectors).
    #[default]
    Passive,
    /// Unconstrained free pin.
    Free,
    /// Unspecified electrical type.
    Unspecified,
    /// Power supply input pin.
    PowerIn,
    /// Power supply output pin (regulators, power sources).
    PowerOut,
    /// Open-collector output pin.
    OpenCollector,
    /// Open-emitter output pin.
    OpenEmitter,
    /// Physically unconnected pin on the package.
    NoConnect,
}

impl PinElectricalType {
    /// Returns the canonical `snake_case` label for this Pin electrical type.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Bidirectional => "bidirectional",
            Self::TriState => "tri_state",
            Self::Passive => "passive",
            Self::Free => "free",
            Self::Unspecified => "unspecified",
            Self::PowerIn => "power_in",
            Self::PowerOut => "power_out",
            Self::OpenCollector => "open_collector",
            Self::OpenEmitter => "open_emitter",
            Self::NoConnect => "no_connect",
        }
    }
}

impl std::fmt::Display for PinElectricalType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Connection state of a Pin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PinState {
    /// Pin is not attached to any Net and not marked No-Connect.
    #[default]
    Floating,
    /// Pin is electrically attached to a named Net.
    Connected {
        /// Canonical name of the Net.
        net: String,
    },
    /// Pin is intentionally left unconnected (explicit No-Connect).
    NoConnect,
}

/// An electrical connection point on a Unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pin {
    /// Pin number (string, e.g., `"1"`, `"3"`, `"A1"`).
    pub number: String,
    /// Pin name (e.g., `"+"`, `"-"`, `"OUT"`, `"~"`).
    pub name: String,
    /// Electrical type used by ERC.
    #[serde(default)]
    pub electrical_type: PinElectricalType,
    /// Current connection state (floating, connected to a Net, or No-Connect).
    #[serde(default)]
    pub state: PinState,
}

impl Pin {
    /// Creates a new floating Pin.
    pub fn new(
        number: impl Into<String>,
        name: impl Into<String>,
        electrical_type: PinElectricalType,
    ) -> Self {
        Self {
            number: number.into(),
            name: name.into(),
            electrical_type,
            state: PinState::Floating,
        }
    }
}

/// How a Power Rail Net is driven electrically.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PowerRailDrive {
    /// Driven internally by a `power_out` Pin on the Circuit (e.g., an on-board regulator).
    #[default]
    Internal,
    /// Driven externally (e.g., via a passive power-entry connector), satisfying ERC and
    /// emitting an isolated `PWR_FLAG` marker on KiCad schematic export.
    External,
}

impl PowerRailDrive {
    /// Returns the canonical `snake_case` drive label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::External => "external",
        }
    }
}

impl std::fmt::Display for PowerRailDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Power Rail designation metadata on a Net.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PowerRail {
    /// Whether this Power Rail is driven internally by a `power_out` Pin or externally
    /// (e.g., via a passive power-entry connector).
    #[serde(default)]
    pub drive: PowerRailDrive,
}

/// A named electrical connection joining Pins across a Circuit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Net {
    /// Stable unique identifier (`net_...`).
    pub id: String,
    /// Unique net name (e.g., `PRE`, `+12V`, `GND`).
    pub name: String,
    /// Optional net class (e.g., `Default`, `Power`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_class: Option<String>,
    /// Present if this Net is designated as a Power Rail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_rail: Option<PowerRail>,
}

impl Net {
    /// Creates a standard signal Net with a generated `net_` ID.
    pub fn new(name: impl Into<String>, net_class: Option<&str>) -> Self {
        Self {
            id: new_id("net"),
            name: name.into(),
            net_class: net_class.map(str::to_owned),
            power_rail: None,
        }
    }

    /// Creates a Power Rail Net with a generated `net_` ID.
    pub fn power_rail(
        name: impl Into<String>,
        net_class: Option<&str>,
        drive: PowerRailDrive,
    ) -> Self {
        Self {
            id: new_id("net"),
            name: name.into(),
            net_class: net_class.map(str::to_owned),
            power_rail: Some(PowerRail { drive }),
        }
    }
}

/// A persisted record excusing a specific ERC Diagnostic with explicit rationale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErcWaiver {
    /// Stable unique identifier (`wvr_...`).
    pub id: String,
    /// ERC rule identifier being waived.
    pub rule: String,
    /// Target entity identifier or address.
    pub target: String,
    /// Human or agent justification for waiving the diagnostic.
    pub rationale: String,
    /// Optional author who recorded the waiver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

impl ErcWaiver {
    /// Creates a new ERC Waiver with a generated `wvr_` ID.
    pub fn new(
        rule: impl Into<String>,
        target: impl Into<String>,
        rationale: impl Into<String>,
        author: Option<&str>,
    ) -> Self {
        Self {
            id: new_id("wvr"),
            rule: rule.into(),
            target: target.into(),
            rationale: rationale.into(),
            author: author.map(str::to_owned),
        }
    }
}

/// Semantic anchor for a Review Pin within a Circuit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    /// Anchored to the whole Circuit.
    Circuit,
    /// Anchored to a Block by ID.
    Block {
        /// Target Block ID.
        id: String,
    },
    /// Anchored to a Component by ID.
    Component {
        /// Target Component ID.
        id: String,
    },
    /// Anchored to a Unit by ID.
    Unit {
        /// Target Unit ID.
        id: String,
    },
    /// Anchored to a Pin on a Component.
    Pin {
        /// Owning Component ID.
        component_id: String,
        /// Pin number.
        pin_number: String,
    },
    /// Anchored to a Net by ID.
    Net {
        /// Target Net ID.
        id: String,
    },
}

/// A single message in a Review Pin discussion thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewMessage {
    /// Author of the message (human or agent).
    pub author: String,
    /// Message text.
    pub body: String,
}

/// A persisted, non-electrical discussion thread anchored to a Circuit entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewPin {
    /// Stable unique identifier (`rpn_...`).
    pub id: String,
    /// Semantic target in the Circuit.
    pub target: ReviewTarget,
    /// Optional human or agent owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Whether the discussion thread is resolved.
    #[serde(default)]
    pub resolved: bool,
    /// True if the anchored target entity was deleted from the Circuit.
    #[serde(default)]
    pub orphaned: bool,
    /// Ordered discussion messages.
    #[serde(default)]
    pub messages: Vec<ReviewMessage>,
}

impl ReviewPin {
    /// Creates a new unresolved, non-orphaned Review Pin with a generated `rpn_` ID
    /// and an initial discussion message.
    pub fn new(
        target: ReviewTarget,
        author: impl Into<String>,
        body: impl Into<String>,
        owner: Option<&str>,
    ) -> Self {
        Self {
            id: new_id("rpn"),
            target,
            owner: owner.map(str::to_owned),
            resolved: false,
            orphaned: false,
            messages: vec![ReviewMessage {
                author: author.into(),
                body: body.into(),
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circuit_defaults_schema_version_sourcing_is_empty_and_pin_types_as_str() {
        let c: Circuit = serde_yaml_ng::from_str("name: demo\n").unwrap();
        assert_eq!(c.schema_version, CIRCUIT_SCHEMA_VERSION);

        assert!(Sourcing::default().is_empty());
        assert!(
            !(Sourcing {
                lcsc: Some("C123".into()),
                ..Sourcing::default()
            })
            .is_empty()
        );

        assert_eq!(PinElectricalType::Input.as_str(), "input");
        assert_eq!(PinElectricalType::Output.as_str(), "output");
        assert_eq!(PinElectricalType::Passive.as_str(), "passive");
        assert_eq!(PinElectricalType::PowerIn.as_str(), "power_in");
        assert_eq!(PinElectricalType::PowerOut.as_str(), "power_out");
        assert_eq!(PinElectricalType::NoConnect.as_str(), "no_connect");
    }

    #[test]
    fn power_rail_rejects_legacy_externally_driven_field() {
        let legacy = "externally_driven: true\n";
        let err = serde_yaml_ng::from_str::<PowerRail>(legacy)
            .expect_err("legacy externally_driven field must fail fast");
        assert!(err.to_string().contains("unknown field"));

        let default_rail: PowerRail = serde_yaml_ng::from_str("{}\n").expect("empty mapping");
        assert_eq!(default_rail.drive, PowerRailDrive::Internal);

        let ext_rail: PowerRail =
            serde_yaml_ng::from_str("drive: external\n").expect("external drive");
        assert_eq!(ext_rail.drive, PowerRailDrive::External);
        assert_eq!(ext_rail.drive.to_string(), "external");
    }
}
