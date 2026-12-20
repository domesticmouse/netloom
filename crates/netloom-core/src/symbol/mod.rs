//! KiCad 10 `.kicad_sym` symbol library parser, `extends` inheritance flattener,
//! and deterministic `<board>.symbols.kicad_sym` lockfile serialization (ADR-0003).

pub mod custom;
pub mod resolver;
pub mod sexpr;

pub use custom::{CustomSymbolSpec, CustomUnitSpec, materialize_custom_symbol};
pub use resolver::{
    PWR_FLAG_SYMBOL_ID, SymbolRefreshDiagnostic, SymbolRefreshOptions, SymbolRefreshReport,
    refresh_lockfile,
};

use std::collections::{BTreeMap, BTreeSet, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::model::{Pin, PinElectricalType, Unit};
use crate::symbol::sexpr::{SExpr, fmt_f64};

/// Default KiCad 10 symbol library format version written to `<board>.symbols.kicad_sym`.
pub const KICAD_SYM_VERSION: u32 = 2024_1209;

/// Maximum allowed `(extends ...)` inheritance hops when flattening symbols.
pub const MAX_EXTENDS_DEPTH: usize = 64;

const STANDARD_SYMBOL_PROPS: &[&str] = &[
    "Reference",
    "Value",
    "Footprint",
    "Datasheet",
    "Description",
];

/// 2D point in KiCad millimeter coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Point {
    /// Horizontal coordinate in mm.
    pub x: f64,
    /// Vertical coordinate in mm.
    pub y: f64,
}

/// KiCad stroke styling for symbol body graphics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Stroke {
    /// Line width in mm (`0` means KiCad default line width).
    pub width: f64,
    /// Stroke style token (e.g., `"default"`, `"solid"`, `"dash"`, `"dot"`).
    pub stroke_type: String,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            width: 0.254,
            stroke_type: "default".to_owned(),
        }
    }
}

/// KiCad fill style for closed symbol shapes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FillType {
    /// Unfilled shape.
    #[default]
    None,
    /// Filled with symbol outline color.
    Outline,
    /// Filled with symbol body background color.
    Background,
}

impl FillType {
    fn parse(token: &str) -> Self {
        match token {
            "outline" => Self::Outline,
            "background" => Self::Background,
            _ => Self::None,
        }
    }

    const fn as_kicad_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Outline => "outline",
            Self::Background => "background",
        }
    }
}

/// Vector graphic primitive inside a KiCad Symbol Definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SymbolGraphic {
    /// Open or closed polyline through `points`.
    Polyline {
        /// Ordered vertex coordinates.
        points: Vec<Point>,
        /// Stroke width and style.
        stroke: Stroke,
        /// Interior fill mode.
        fill: FillType,
    },
    /// Axis-aligned rectangle from `start` to `end`.
    Rectangle {
        /// First corner coordinate.
        start: Point,
        /// Opposite corner coordinate.
        end: Point,
        /// Stroke width and style.
        stroke: Stroke,
        /// Interior fill mode.
        fill: FillType,
    },
    /// Circle defined by `center` and `radius`.
    Circle {
        /// Center coordinate.
        center: Point,
        /// Radius in mm.
        radius: f64,
        /// Stroke width and style.
        stroke: Stroke,
        /// Interior fill mode.
        fill: FillType,
    },
    /// Three-point circular arc (`start`, `mid`, `end`).
    Arc {
        /// Start point on the arc.
        start: Point,
        /// Midpoint on the arc.
        mid: Point,
        /// End point on the arc.
        end: Point,
        /// Stroke width and style.
        stroke: Stroke,
        /// Interior fill mode.
        fill: FillType,
    },
    /// Cubic/poly Bezier curve defined by control points.
    Bezier {
        /// Control points.
        points: Vec<Point>,
        /// Stroke width and style.
        stroke: Stroke,
        /// Interior fill mode.
        fill: FillType,
    },
    /// Static text label inside a symbol body.
    Text {
        /// Text content.
        text: String,
        /// Position `(x, y)` in mm.
        at: Point,
        /// Rotation angle in degrees.
        angle: f64,
        /// Font size `(width, height)` in mm.
        font_size: (f64, f64),
    },
}

/// KiCad pin graphic style (line, inverted bubble, clock wedge, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PinGraphicStyle(pub String);

impl Default for PinGraphicStyle {
    fn default() -> Self {
        Self("line".to_owned())
    }
}

/// A single Pin definition inside a `SymbolUnit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolPin {
    /// Pin number (e.g., `"1"`, `"3"`, `"A1"`).
    pub number: String,
    /// Pin name (e.g., `"+"`, `"-"`, `"V+"`, `"~"`, `""`).
    pub name: String,
    /// Electrical type used by ERC.
    pub electrical_type: PinElectricalType,
    /// Graphic pin style (e.g., `"line"`, `"inverted"`, `"clock"`).
    pub graphic_style: PinGraphicStyle,
    /// Pin connection point position `(x, y)` in mm.
    pub at: Point,
    /// Pin orientation angle in degrees (`0`, `90`, `180`, `270`).
    pub angle: f64,
    /// Pin stem length in mm.
    pub length: f64,
    /// Whether this pin is hidden in schematic rendering.
    pub hide: bool,
}

/// A KiCad symbol property (e.g., `Reference`, `Value`, `Footprint`, `Datasheet`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolProperty {
    /// Property key (e.g., `"Reference"`, `"Value"`).
    pub name: String,
    /// Property value.
    pub value: String,
    /// Placement coordinate `(x, y)` in mm.
    pub at: Point,
    /// Rotation angle in degrees.
    pub angle: f64,
    /// Whether this property is hidden.
    pub hide: bool,
}

/// Geometry and Pins for one numbered Unit (1..=N) of a `SymbolDefinition`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolUnit {
    /// 1-based unit number matching KiCad's `<symbol>_<unit>_<style>` convention.
    pub unit_number: u32,
    /// Body style index (`1` for standard representation).
    pub body_style: u32,
    /// Unit-specific vector graphics.
    pub graphics: Vec<SymbolGraphic>,
    /// Pins belonging to this Unit.
    pub pins: Vec<SymbolPin>,
}

/// KiCad power symbol scope declared by `(power)`, `(power global)`, or `(power local)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PowerScope {
    /// Bare `(power)` without an explicit scope token.
    Unspecified,
    /// Global power symbol (`(power global)`).
    Global,
    /// Local power symbol (`(power local)`).
    Local,
}

/// Immutable, flattened KiCad 10 Symbol Definition stored in `<board>.symbols.kicad_sym`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI/domain state flags modeled directly as booleans"
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolDefinition {
    /// Canonical KiCad library ID (e.g., `"Amplifier_Operational:TL074"`).
    pub symbol_id: String,
    /// Optional KiCad power symbol scope (`(power)`, `(power global)`, or `(power local)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_scope: Option<PowerScope>,
    /// Whether instances appear in BOM by default (`(in_bom yes)`).
    pub in_bom: bool,
    /// Whether instances appear on PCB by default (`(on_board yes)`).
    pub on_board: bool,
    /// Optional pin name offset in mm (`(pin_names (offset ...))`).
    pub pin_names_offset: Option<f64>,
    /// Whether pin names are hidden (`(pin_names hide)` / `(pin_names (hide yes))`).
    pub pin_names_hide: bool,
    /// Whether pin numbers are hidden (`(pin_numbers hide)` / `(pin_numbers (hide yes))`).
    pub pin_numbers_hide: bool,
    /// Flattened symbol properties keyed deterministically by property name.
    pub properties: BTreeMap<String, SymbolProperty>,
    /// Shared unit-0 graphics painted on every Unit of this Symbol Definition.
    pub shared_graphics: Vec<SymbolGraphic>,
    /// Shared unit-0 pins present on every Unit of this Symbol Definition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_pins: Vec<SymbolPin>,
    /// Numbered Units (`1..=N`) in deterministic order.
    pub units: BTreeMap<u32, SymbolUnit>,
}

impl SymbolDefinition {
    /// Returns `true` if this symbol is a KiCad power symbol.
    pub const fn is_power(&self) -> bool {
        self.power_scope.is_some()
    }

    /// Returns the value of a named property (e.g., `"Reference"`, `"Value"`, `"Datasheet"`).
    pub fn property_value(&self, name: &str) -> Option<&str> {
        self.properties.get(name).map(|p| p.value.as_str())
    }

    /// Returns an iterator over all pins belonging to `unit_number`, followed by unit-0
    /// `shared_pins`.
    pub fn unit_pins(&self, unit_number: u32) -> impl Iterator<Item = &SymbolPin> {
        self.units
            .get(&unit_number)
            .into_iter()
            .flat_map(|u| u.pins.iter())
            .chain(self.shared_pins.iter())
    }

    /// Eagerly instantiates all domain `Unit`s and `Pin`s for a Component referencing this
    /// Symbol Definition.
    pub fn instantiate_units(&self) -> Vec<Unit> {
        let multi_unit = self.units.len() > 1;
        self.units
            .values()
            .map(|su| {
                let label = multi_unit.then(|| unit_number_to_label(su.unit_number));
                let pins = self
                    .unit_pins(su.unit_number)
                    .map(|sp| Pin::new(sp.number.clone(), sp.name.clone(), sp.electrical_type))
                    .collect();
                Unit::new(su.unit_number, label.as_deref(), None, pins)
            })
            .collect()
    }

    /// Serializes this flattened Symbol Definition to a KiCad 10 `(symbol ...)` S-expression
    /// with zero `(extends ...)` directives.
    pub fn to_sexpr(&self) -> SExpr {
        self.to_sexpr_with_lib_id(&self.symbol_id, false)
    }

    /// Serializes this flattened Symbol Definition to a KiCad 10 `(symbol ...)` S-expression
    /// using `lib_id` as the top-level symbol name.
    ///
    /// When `strip_lib_prefix_for_subsymbols` is `true` (as required inside `.kicad_sch`
    /// `(lib_symbols ...)`), child sub-symbol names strip the leading `<Lib>:` prefix.
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    pub fn to_sexpr_with_lib_id(
        &self,
        lib_id: &str,
        strip_lib_prefix_for_subsymbols: bool,
    ) -> SExpr {
        let sub_prefix = if strip_lib_prefix_for_subsymbols {
            lib_id
                .split_once(':')
                .filter(|(l, p)| !l.is_empty() && !p.is_empty())
                .map_or(lib_id, |(_, part)| part)
        } else {
            lib_id
        };

        let mut items = vec![
            SExpr::Atom("symbol".into()),
            SExpr::Quoted(lib_id.to_owned()),
        ];

        match self.power_scope {
            Some(PowerScope::Global) => items.push(SExpr::List(vec![
                SExpr::Atom("power".into()),
                SExpr::Atom("global".into()),
            ])),
            Some(PowerScope::Local) => items.push(SExpr::List(vec![
                SExpr::Atom("power".into()),
                SExpr::Atom("local".into()),
            ])),
            Some(PowerScope::Unspecified) => {
                items.push(SExpr::List(vec![SExpr::Atom("power".into())]));
            }
            None => {}
        }
        if self.pin_numbers_hide {
            items.push(SExpr::List(vec![
                SExpr::Atom("pin_numbers".into()),
                SExpr::List(vec![SExpr::Atom("hide".into()), SExpr::Atom("yes".into())]),
            ]));
        }
        if self.pin_names_offset.is_some() || self.pin_names_hide {
            let mut pn = vec![SExpr::Atom("pin_names".into())];
            if let Some(offset) = self.pin_names_offset {
                pn.push(SExpr::List(vec![
                    SExpr::Atom("offset".into()),
                    SExpr::Atom(fmt_f64(offset)),
                ]));
            }
            if self.pin_names_hide {
                pn.push(SExpr::List(vec![
                    SExpr::Atom("hide".into()),
                    SExpr::Atom("yes".into()),
                ]));
            }
            items.push(SExpr::List(pn));
        }

        items.push(SExpr::List(vec![
            SExpr::Atom("exclude_from_sim".into()),
            SExpr::Atom("no".into()),
        ]));
        items.push(SExpr::List(vec![
            SExpr::Atom("in_bom".into()),
            SExpr::Atom(if self.in_bom { "yes" } else { "no" }.into()),
        ]));
        items.push(SExpr::List(vec![
            SExpr::Atom("on_board".into()),
            SExpr::Atom(if self.on_board { "yes" } else { "no" }.into()),
        ]));

        // Emit standard properties first in canonical order, then remaining properties alphabetically.
        for &key in STANDARD_SYMBOL_PROPS {
            if let Some(prop) = self.properties.get(key) {
                items.push(property_to_sexpr(prop));
            }
        }
        for (key, prop) in &self.properties {
            if !STANDARD_SYMBOL_PROPS.contains(&key.as_str()) {
                items.push(property_to_sexpr(prop));
            }
        }

        // Shared unit 0 pins, if any.
        if !self.shared_pins.is_empty() {
            let mut sub = vec![
                SExpr::Atom("symbol".into()),
                SExpr::Quoted(format!("{sub_prefix}_0_0")),
            ];
            for p in &self.shared_pins {
                sub.push(pin_to_sexpr(p));
            }
            items.push(SExpr::List(sub));
        }

        // Shared unit 0 graphics, if any.
        if !self.shared_graphics.is_empty() {
            let mut sub = vec![
                SExpr::Atom("symbol".into()),
                SExpr::Quoted(format!("{sub_prefix}_0_1")),
            ];
            for g in &self.shared_graphics {
                sub.push(graphic_to_sexpr(g));
            }
            items.push(SExpr::List(sub));
        }

        // Unit-specific sub-symbols 1..=N (omit empty units so unit-0-only symbols do not emit `_1_1`).
        for unit in self.units.values() {
            if unit.graphics.is_empty() && unit.pins.is_empty() {
                continue;
            }
            let mut sub = vec![
                SExpr::Atom("symbol".into()),
                SExpr::Quoted(format!(
                    "{sub_prefix}_{}_{}",
                    unit.unit_number, unit.body_style
                )),
            ];
            for g in &unit.graphics {
                sub.push(graphic_to_sexpr(g));
            }
            for p in &unit.pins {
                sub.push(pin_to_sexpr(p));
            }
            items.push(SExpr::List(sub));
        }

        items.push(SExpr::List(vec![
            SExpr::Atom("embedded_fonts".into()),
            SExpr::Atom("no".into()),
        ]));

        SExpr::List(items)
    }
}

/// Collection of flattened KiCad 10 Symbol Definitions (in-memory representation of a
/// `.kicad_sym` library or `<board>.symbols.kicad_sym` lockfile).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolLibrary {
    /// KiCad symbol library format version.
    pub version: u32,
    /// Generator string written in header.
    pub generator: String,
    /// Flattened Symbol Definitions sorted deterministically by `symbol_id`.
    pub symbols: BTreeMap<String, SymbolDefinition>,
}

impl Default for SymbolLibrary {
    fn default() -> Self {
        Self::new()
    }
}

/// Classification of a non-fatal diagnostic emitted while partially parsing a `.kicad_sym` file.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SymbolDiagnosticKind {
    /// A malformed `(symbol ...)` entry was skipped while partially loading an external library.
    SkippedMalformed,
    /// Two or more top-level `(symbol ...)` entries shared the same symbol ID in one file.
    DuplicateSymbol,
}

impl SymbolDiagnosticKind {
    /// Returns the canonical `snake_case` identifier for this diagnostic kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SkippedMalformed => "skipped_malformed",
            Self::DuplicateSymbol => "duplicate_symbol",
        }
    }
}

/// Per-symbol diagnostic recorded by `SymbolLibrary::parse_partial` or
/// `SymbolLibrary::parse_with_lib_prefix_partial`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SymbolParseDiagnostic {
    /// Canonical symbol ID (or `"<unnamed #N>"` when a top-level `(symbol)` has no name token).
    pub symbol_id: String,
    /// Diagnostic category.
    pub kind: SymbolDiagnosticKind,
    /// Human-readable validation or duplicate-name explanation.
    pub message: String,
}

/// Result of partially parsing an external `.kicad_sym` library with per-symbol error isolation.
#[derive(Debug, Clone, PartialEq)]
pub struct PartialSymbolLibrary {
    /// Flattened valid Symbol Definitions loaded from the file.
    pub library: SymbolLibrary,
    /// All non-fatal diagnostics recorded while parsing the file.
    pub diagnostics: Vec<SymbolParseDiagnostic>,
    /// Final per-symbol parse/validation errors keyed by canonical `symbol_id`.
    pub(crate) failed_symbols: BTreeMap<String, String>,
}

impl PartialSymbolLibrary {
    /// Wraps a strictly parsed `SymbolLibrary` with no diagnostics or failed symbols.
    pub(crate) fn from_strict(library: SymbolLibrary) -> Self {
        Self {
            library,
            diagnostics: Vec::new(),
            failed_symbols: BTreeMap::new(),
        }
    }

    /// Returns the parse/validation error for `symbol_id` if its final outcome in this file was malformed.
    #[must_use]
    pub fn failure_reason(&self, symbol_id: &str) -> Option<&str> {
        self.failed_symbols.get(symbol_id).map(String::as_str)
    }
}

impl SymbolLibrary {
    /// Creates an empty `SymbolLibrary` with KiCad 10 defaults.
    pub fn new() -> Self {
        Self {
            version: KICAD_SYM_VERSION,
            generator: "netloom".to_owned(),
            symbols: BTreeMap::new(),
        }
    }

    /// Parses a KiCad 10 `.kicad_sym` file and flattens all `(extends ...)` inheritance chains.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Validation`] if `input` is not a valid KiCad S-expression symbol
    /// library or contains cyclic or unresolvable `(extends ...)` chains.
    pub fn parse(input: &str) -> Result<Self, CoreError> {
        parse_library_internal(input, None, true).map(|partial| partial.library)
    }

    /// Parses a KiCad 10 `.kicad_sym` file, flattens all `(extends ...)` chains, and qualifies
    /// bare symbol names as `"{lib_name}:{name}"`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Validation`] if `input` is not a valid KiCad S-expression symbol
    /// library or contains cyclic or unresolvable `(extends ...)` chains.
    pub fn parse_with_lib_prefix(input: &str, lib_name: &str) -> Result<Self, CoreError> {
        parse_library_internal(input, Some(lib_name), true).map(|partial| partial.library)
    }

    /// Partially parses a syntactically valid KiCad 10 `.kicad_sym` file, isolating per-symbol
    /// validation failures and returning loaded symbols alongside structured diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Validation`] if `input` fails S-expression syntax parsing, exceeds
    /// `MAX_SEXPR_DEPTH`, or does not have a top-level `(kicad_symbol_lib ...)` form.
    pub fn parse_partial(input: &str) -> Result<PartialSymbolLibrary, CoreError> {
        parse_library_internal(input, None, false)
    }

    /// Partially parses a syntactically valid KiCad 10 `.kicad_sym` file, qualifying bare symbol
    /// names as `"{lib_name}:{name}"` while isolating per-symbol validation failures.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Validation`] if `input` fails S-expression syntax parsing, exceeds
    /// `MAX_SEXPR_DEPTH`, or does not have a top-level `(kicad_symbol_lib ...)` form.
    pub fn parse_with_lib_prefix_partial(
        input: &str,
        lib_name: &str,
    ) -> Result<PartialSymbolLibrary, CoreError> {
        parse_library_internal(input, Some(lib_name), false)
    }

    /// Looks up a flattened Symbol Definition by its canonical `symbol_id`.
    pub fn get(&self, symbol_id: &str) -> Option<&SymbolDefinition> {
        self.symbols.get(symbol_id)
    }

    /// Inserts or replaces a flattened Symbol Definition.
    pub fn insert(&mut self, def: SymbolDefinition) {
        self.symbols.insert(def.symbol_id.clone(), def);
    }

    /// Serializes this library deterministically into a flattened KiCad 10 `.kicad_sym` file.
    pub fn to_kicad_sym(&self) -> String {
        let mut root = vec![
            SExpr::Atom("kicad_symbol_lib".into()),
            SExpr::List(vec![
                SExpr::Atom("version".into()),
                SExpr::Atom(self.version.to_string()),
            ]),
            SExpr::List(vec![
                SExpr::Atom("generator".into()),
                SExpr::Quoted(self.generator.clone()),
            ]),
            SExpr::List(vec![
                SExpr::Atom("generator_version".into()),
                SExpr::Quoted("0.1".into()),
            ]),
        ];

        for def in self.symbols.values() {
            root.push(def.to_sexpr());
        }

        SExpr::List(root).to_kicad_string()
    }
}

/// Converts a 1-based KiCad unit number into its conventional alphabetic label (`1 -> "A"`..`26 -> "Z"`),
/// falling back to the decimal string for out-of-range values (`0` or `>= 27`).
pub fn unit_number_to_label(unit_number: u32) -> String {
    if let Some(offset) = unit_number
        .checked_sub(1)
        .and_then(|n| u8::try_from(n).ok())
        && offset < 26
    {
        char::from(b'A' + offset).to_string()
    } else {
        unit_number.to_string()
    }
}

/// Raw unflattened symbol parsed from a `.kicad_sym` file before `extends` resolution.
#[derive(Debug, Clone)]
struct RawSymbol {
    name: String,
    extends: Option<String>,
    power_scope: Option<PowerScope>,
    in_bom: Option<bool>,
    on_board: Option<bool>,
    pin_names_offset: Option<f64>,
    pin_names_hide: bool,
    pin_numbers_hide: bool,
    properties: BTreeMap<String, SymbolProperty>,
    shared_graphics: Vec<SymbolGraphic>,
    shared_pins: Vec<SymbolPin>,
    units: BTreeMap<u32, SymbolUnit>,
}

fn qualify_symbol_name(name: &str, lib_prefix: Option<&str>) -> String {
    match lib_prefix {
        Some(prefix) if !name.contains(':') => format!("{prefix}:{name}"),
        _ => name.to_owned(),
    }
}

struct Phase1State<'a> {
    lib_prefix: Option<&'a str>,
    strict: bool,
    raw_symbols: BTreeMap<String, RawSymbol>,
    phase1_errors: BTreeMap<String, String>,
    seen_qualified_names: BTreeSet<String>,
    diagnostics: Vec<SymbolParseDiagnostic>,
    symbol_index: usize,
}

impl Phase1State<'_> {
    fn ingest_symbol(&mut self, child: &SExpr) -> Result<(), CoreError> {
        self.symbol_index += 1;
        let maybe_raw_name = child
            .as_list()
            .and_then(|l| l.get(1))
            .and_then(SExpr::as_str)
            .map(str::to_owned);

        let Some(raw_name) = maybe_raw_name else {
            if self.strict {
                return Err(CoreError::Validation("symbol missing name".into()));
            }
            self.diagnostics.push(SymbolParseDiagnostic {
                symbol_id: format!("<unnamed #{}>", self.symbol_index),
                kind: SymbolDiagnosticKind::SkippedMalformed,
                message: "symbol missing name".to_owned(),
            });
            return Ok(());
        };

        let qualified_name = qualify_symbol_name(&raw_name, self.lib_prefix);
        if !self.strict && !self.seen_qualified_names.insert(qualified_name.clone()) {
            self.diagnostics.push(SymbolParseDiagnostic {
                symbol_id: qualified_name.clone(),
                kind: SymbolDiagnosticKind::DuplicateSymbol,
                message: "duplicate symbol definition; later definition takes precedence"
                    .to_owned(),
            });
        }

        match parse_raw_symbol(child) {
            Ok(raw) => {
                if !self.strict {
                    let prefix = self.lib_prefix;
                    self.raw_symbols.retain(|k, _| {
                        k == &raw_name || qualify_symbol_name(k, prefix) != qualified_name
                    });
                    self.phase1_errors
                        .retain(|k, _| qualify_symbol_name(k, prefix) != qualified_name);
                }
                self.raw_symbols.insert(raw.name.clone(), raw);
            }
            Err(err) => {
                if self.strict {
                    return Err(err);
                }
                let msg = err.to_string();
                let prefix = self.lib_prefix;
                self.diagnostics.push(SymbolParseDiagnostic {
                    symbol_id: qualified_name.clone(),
                    kind: SymbolDiagnosticKind::SkippedMalformed,
                    message: msg.clone(),
                });
                self.raw_symbols
                    .retain(|k, _| qualify_symbol_name(k, prefix) != qualified_name);
                self.phase1_errors
                    .retain(|k, _| qualify_symbol_name(k, prefix) != qualified_name);
                self.phase1_errors.insert(raw_name, msg);
            }
        }
        Ok(())
    }
}

fn parse_library_internal(
    input: &str,
    lib_prefix: Option<&str>,
    strict: bool,
) -> Result<PartialSymbolLibrary, CoreError> {
    let root = SExpr::parse(input)?;
    let items = root.as_list().ok_or_else(|| {
        CoreError::Validation("expected top-level S-expression list in .kicad_sym".into())
    })?;
    if items.first().and_then(SExpr::as_str) != Some("kicad_symbol_lib") {
        return Err(CoreError::Validation(
            "expected top-level (kicad_symbol_lib ...) form".into(),
        ));
    }

    let mut version = KICAD_SYM_VERSION;
    let mut generator = "netloom".to_owned();
    let mut phase1 = Phase1State {
        lib_prefix,
        strict,
        raw_symbols: BTreeMap::new(),
        phase1_errors: BTreeMap::new(),
        seen_qualified_names: BTreeSet::new(),
        diagnostics: Vec::new(),
        symbol_index: 0,
    };

    for child in items.get(1..).unwrap_or_default() {
        match child.tag() {
            Some("version") => {
                if let Some(v) = child
                    .as_list()
                    .and_then(|l| l.get(1))
                    .and_then(SExpr::as_str)
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    version = v;
                }
            }
            Some("generator") => {
                if let Some(g) = child
                    .as_list()
                    .and_then(|l| l.get(1))
                    .and_then(SExpr::as_str)
                {
                    g.clone_into(&mut generator);
                }
            }
            Some("symbol") => phase1.ingest_symbol(child)?,
            _ => {}
        }
    }

    let mut resolved: BTreeMap<String, SymbolDefinition> = BTreeMap::new();
    let mut resolved_depth: BTreeMap<String, usize> = BTreeMap::new();
    let mut failed_symbols: BTreeMap<String, String> = BTreeMap::new();

    for (raw_name, msg) in &phase1.phase1_errors {
        let qualified = qualify_symbol_name(raw_name, lib_prefix);
        failed_symbols.insert(qualified, msg.clone());
    }

    for name in phase1.raw_symbols.keys() {
        if let Err(err) = resolve_symbol(
            name,
            &phase1.raw_symbols,
            &phase1.phase1_errors,
            &mut resolved,
            &mut resolved_depth,
        ) {
            if strict {
                return Err(err);
            }
            let qualified = qualify_symbol_name(name, lib_prefix);
            let msg = err.to_string();
            phase1.diagnostics.push(SymbolParseDiagnostic {
                symbol_id: qualified.clone(),
                kind: SymbolDiagnosticKind::SkippedMalformed,
                message: msg.clone(),
            });
            failed_symbols.insert(qualified, msg);
        }
    }

    let mut final_symbols = BTreeMap::new();
    for (name, mut def) in resolved {
        let qualified = qualify_symbol_name(&name, lib_prefix);
        def.symbol_id.clone_from(&qualified);
        final_symbols.insert(qualified, def);
    }

    Ok(PartialSymbolLibrary {
        library: SymbolLibrary {
            version,
            generator,
            symbols: final_symbols,
        },
        diagnostics: phase1.diagnostics,
        failed_symbols,
    })
}

fn resolve_symbol(
    start_name: &str,
    raw_map: &BTreeMap<String, RawSymbol>,
    phase1_errors: &BTreeMap<String, String>,
    resolved: &mut BTreeMap<String, SymbolDefinition>,
    resolved_depth: &mut BTreeMap<String, usize>,
) -> Result<(), CoreError> {
    if resolved.contains_key(start_name) {
        return Ok(());
    }

    let mut chain: Vec<&str> = Vec::new();
    let mut visiting: HashSet<&str> = HashSet::new();
    let mut current = start_name;

    while !resolved.contains_key(current) {
        if !visiting.insert(current) {
            return Err(CoreError::Validation(format!(
                "cyclic symbol extends inheritance involving '{current}'"
            )));
        }
        let raw = raw_map.get(current).ok_or_else(|| {
            if let Some(parent_err) = phase1_errors.get(current) {
                CoreError::Validation(format!(
                    "symbol '{start_name}' extends malformed symbol '{current}': {parent_err}"
                ))
            } else {
                CoreError::NotFound {
                    kind: "symbol",
                    target: current.to_owned(),
                }
            }
        })?;
        chain.push(current);
        if let Some(parent_name) = raw.extends.as_deref() {
            current = parent_name;
        } else {
            break;
        }
    }

    for name in chain.into_iter().rev() {
        let raw = &raw_map[name];
        let (def, depth) = if let Some(parent_name) = raw.extends.as_deref() {
            let depth = resolved_depth[parent_name] + 1;
            if depth > MAX_EXTENDS_DEPTH {
                return Err(CoreError::Validation(format!(
                    "symbol '{name}' extends inheritance depth {depth} exceeds limit of {MAX_EXTENDS_DEPTH}"
                )));
            }
            (merge_extended_symbol(raw, &resolved[parent_name]), depth)
        } else {
            (build_base_symbol(raw), 0)
        };

        resolved_depth.insert(name.to_owned(), depth);
        resolved.insert(name.to_owned(), def);
    }

    Ok(())
}

fn merge_extended_symbol(raw: &RawSymbol, parent: &SymbolDefinition) -> SymbolDefinition {
    let mut merged = parent.clone();
    merged.symbol_id.clone_from(&raw.name);
    match raw.power_scope {
        Some(scope @ (PowerScope::Global | PowerScope::Local)) => {
            merged.power_scope = Some(scope);
        }
        Some(PowerScope::Unspecified) if merged.power_scope.is_none() => {
            merged.power_scope = Some(PowerScope::Unspecified);
        }
        Some(PowerScope::Unspecified) | None => {}
    }
    if let Some(in_bom) = raw.in_bom {
        merged.in_bom = in_bom;
    }
    if let Some(on_board) = raw.on_board {
        merged.on_board = on_board;
    }
    if let Some(offset) = raw.pin_names_offset {
        merged.pin_names_offset = Some(offset);
    }
    if raw.pin_names_hide {
        merged.pin_names_hide = true;
    }
    if raw.pin_numbers_hide {
        merged.pin_numbers_hide = true;
    }
    for (k, v) in &raw.properties {
        merged.properties.insert(k.clone(), v.clone());
    }
    if !raw.shared_graphics.is_empty() {
        merged.shared_graphics.extend(raw.shared_graphics.clone());
    }
    if !raw.shared_pins.is_empty() {
        merged.shared_pins.extend(raw.shared_pins.clone());
    }
    for (unit_num, unit) in &raw.units {
        merged.units.insert(*unit_num, unit.clone());
    }
    merged
}

fn build_base_symbol(raw: &RawSymbol) -> SymbolDefinition {
    let mut units = raw.units.clone();
    // Ensure symbols with only unit-0 shared pins/graphics (no explicit numbered units)
    // still have an empty Unit 1 so every Component instantiates at least Unit 1.
    if units.is_empty() {
        units.insert(
            1,
            SymbolUnit {
                unit_number: 1,
                body_style: 1,
                graphics: Vec::new(),
                pins: Vec::new(),
            },
        );
    }

    SymbolDefinition {
        symbol_id: raw.name.clone(),
        power_scope: raw.power_scope,
        in_bom: raw.in_bom.unwrap_or(raw.power_scope.is_none()),
        on_board: raw.on_board.unwrap_or(raw.power_scope.is_none()),
        pin_names_offset: raw.pin_names_offset,
        pin_names_hide: raw.pin_names_hide,
        pin_numbers_hide: raw.pin_numbers_hide,
        properties: raw.properties.clone(),
        shared_graphics: raw.shared_graphics.clone(),
        shared_pins: raw.shared_pins.clone(),
        units,
    }
}

fn parse_raw_symbol(expr: &SExpr) -> Result<RawSymbol, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for symbol".into()))?;
    let name = items
        .get(1)
        .and_then(SExpr::as_str)
        .ok_or_else(|| CoreError::Validation("symbol missing name".into()))?
        .to_owned();

    let mut raw = RawSymbol {
        name,
        extends: None,
        power_scope: None,
        in_bom: None,
        on_board: None,
        pin_names_offset: None,
        pin_names_hide: false,
        pin_numbers_hide: false,
        properties: BTreeMap::new(),
        shared_graphics: Vec::new(),
        shared_pins: Vec::new(),
        units: BTreeMap::new(),
    };

    for child in items.get(2..).unwrap_or_default() {
        match child.tag() {
            Some("extends") => {
                if let Some(parent) = child
                    .as_list()
                    .and_then(|l| l.get(1))
                    .and_then(SExpr::as_str)
                {
                    raw.extends = Some(parent.to_owned());
                }
            }
            Some("power") => {
                let scope = match child
                    .as_list()
                    .and_then(|l| l.get(1))
                    .and_then(SExpr::as_str)
                {
                    Some("global") => PowerScope::Global,
                    Some("local") => PowerScope::Local,
                    _ => PowerScope::Unspecified,
                };
                raw.power_scope = Some(scope);
            }
            Some("in_bom") => raw.in_bom = parse_bool_field(child),
            Some("on_board") => raw.on_board = parse_bool_field(child),
            Some("pin_names") => parse_pin_names_flags(child, &mut raw),
            Some("pin_numbers") => {
                if has_hide_flag(child) {
                    raw.pin_numbers_hide = true;
                }
            }
            Some("property") => {
                let prop = parse_property(child)?;
                raw.properties.insert(prop.name.clone(), prop);
            }
            Some("symbol") => parse_sub_symbol(child, &mut raw)?,
            _ => {}
        }
    }

    Ok(raw)
}

fn parse_pin_names_flags(expr: &SExpr, raw: &mut RawSymbol) {
    let Some(items) = expr.as_list() else {
        return;
    };
    for child in items.get(1..).unwrap_or_default() {
        if child.as_str() == Some("hide") {
            raw.pin_names_hide = true;
        } else if child.tag() == Some("hide") {
            if parse_bool_field(child) != Some(false) {
                raw.pin_names_hide = true;
            }
        } else if child.tag() == Some("offset")
            && let Some(val) = child.as_list().and_then(|l| parse_f64_at(l, 1))
        {
            raw.pin_names_offset = Some(val);
        }
    }
}

fn has_hide_flag(expr: &SExpr) -> bool {
    let Some(items) = expr.as_list() else {
        return false;
    };
    for child in items.get(1..).unwrap_or_default() {
        if child.as_str() == Some("hide") {
            return true;
        }
        if child.tag() == Some("hide") && parse_bool_field(child) != Some(false) {
            return true;
        }
    }
    false
}

fn parse_bool_field(expr: &SExpr) -> Option<bool> {
    match expr.as_list()?.get(1)?.as_str()? {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

fn parse_property(expr: &SExpr) -> Result<SymbolProperty, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for property".into()))?;
    let name = items
        .get(1)
        .and_then(SExpr::as_str)
        .ok_or_else(|| CoreError::Validation("property missing name".into()))?
        .to_owned();
    let value = items
        .get(2)
        .and_then(SExpr::as_str)
        .ok_or_else(|| CoreError::Validation("property missing value".into()))?
        .to_owned();

    let mut at = Point { x: 0.0, y: 0.0 };
    let mut angle = 0.0;
    let mut hide = false;

    for child in items.get(3..).unwrap_or_default() {
        match child.tag() {
            Some("at") => {
                let (pt, ang) = parse_at(child);
                at = pt;
                angle = ang;
            }
            Some("hide") if parse_bool_field(child) != Some(false) => {
                hide = true;
            }
            Some("effects") if has_hide_flag(child) => {
                hide = true;
            }
            _ => {}
        }
    }

    Ok(SymbolProperty {
        name,
        value,
        at,
        angle,
        hide,
    })
}

fn parse_sub_symbol(expr: &SExpr, raw: &mut RawSymbol) -> Result<(), CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for sub-symbol".into()))?;
    let sub_name = items
        .get(1)
        .and_then(SExpr::as_str)
        .ok_or_else(|| CoreError::Validation("sub-symbol missing name".into()))?;

    let (unit_num, body_style) = parse_sub_symbol_suffix(sub_name)?;

    // Ignore alternate De Morgan body styles (style > 1) when standard style (0 or 1) is used.
    if body_style > 1 {
        return Ok(());
    }

    let mut graphics = Vec::new();
    let mut pins = Vec::new();

    for child in items.get(2..).unwrap_or_default() {
        match child.tag() {
            Some("polyline") => graphics.push(parse_polyline(child)?),
            Some("rectangle") => graphics.push(parse_rectangle(child)?),
            Some("circle") => graphics.push(parse_circle(child)?),
            Some("arc") => graphics.push(parse_arc(child)?),
            Some("bezier") => graphics.push(parse_bezier(child)?),
            Some("text") => graphics.push(parse_text(child)?),
            Some("pin") => pins.push(parse_pin(child)?),
            _ => {}
        }
    }

    if unit_num == 0 {
        raw.shared_graphics.extend(graphics);
        raw.shared_pins.extend(pins);
    } else {
        let entry = raw.units.entry(unit_num).or_insert_with(|| SymbolUnit {
            unit_number: unit_num,
            body_style: 1,
            graphics: Vec::new(),
            pins: Vec::new(),
        });
        entry.graphics.extend(graphics);
        entry.pins.extend(pins);
    }

    Ok(())
}

fn parse_sub_symbol_suffix(sub_name: &str) -> Result<(u32, u32), CoreError> {
    let mut parts = sub_name.rsplitn(3, '_');
    let style_str = parts
        .next()
        .ok_or_else(|| CoreError::Validation(format!("invalid sub-symbol name '{sub_name}'")))?;
    let unit_str = parts
        .next()
        .ok_or_else(|| CoreError::Validation(format!("invalid sub-symbol name '{sub_name}'")))?;
    let unit_num = unit_str.parse::<u32>().map_err(|_| {
        CoreError::Validation(format!(
            "invalid unit number in sub-symbol name '{sub_name}'"
        ))
    })?;
    let body_style = style_str.parse::<u32>().map_err(|_| {
        CoreError::Validation(format!(
            "invalid body style in sub-symbol name '{sub_name}'"
        ))
    })?;
    Ok((unit_num, body_style))
}

fn parse_pin(expr: &SExpr) -> Result<SymbolPin, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for pin".into()))?;
    let elec_str = items
        .get(1)
        .and_then(SExpr::as_str)
        .ok_or_else(|| CoreError::Validation("pin missing electrical type".into()))?;
    let electrical_type = parse_electrical_type(elec_str)?;
    let graphic_style = PinGraphicStyle(
        items
            .get(2)
            .and_then(SExpr::as_str)
            .unwrap_or("line")
            .to_owned(),
    );

    let mut at = Point { x: 0.0, y: 0.0 };
    let mut angle = 0.0;
    let mut length = 2.54;
    let mut name = String::new();
    let mut number = String::new();
    let mut hide = false;

    for child in items.get(3..).unwrap_or_default() {
        if child.as_str() == Some("hide") {
            hide = true;
            continue;
        }
        match child.tag() {
            Some("at") => {
                let (pt, ang) = parse_at(child);
                at = pt;
                angle = ang;
            }
            Some("length") => {
                if let Some(len) = child.as_list().and_then(|l| parse_f64_at(l, 1)) {
                    length = len;
                }
            }
            Some("name") => {
                if let Some(s) = child
                    .as_list()
                    .and_then(|l| l.get(1))
                    .and_then(SExpr::as_str)
                {
                    s.clone_into(&mut name);
                }
            }
            Some("number") => {
                if let Some(s) = child
                    .as_list()
                    .and_then(|l| l.get(1))
                    .and_then(SExpr::as_str)
                {
                    s.clone_into(&mut number);
                }
            }
            Some("hide") if parse_bool_field(child) != Some(false) => {
                hide = true;
            }
            _ => {}
        }
    }

    if number.is_empty() {
        return Err(CoreError::Validation("pin missing number".into()));
    }

    Ok(SymbolPin {
        number,
        name,
        electrical_type,
        graphic_style,
        at,
        angle,
        length,
        hide,
    })
}

fn parse_electrical_type(token: &str) -> Result<PinElectricalType, CoreError> {
    match token {
        "input" => Ok(PinElectricalType::Input),
        "output" => Ok(PinElectricalType::Output),
        "bidirectional" => Ok(PinElectricalType::Bidirectional),
        "tri_state" => Ok(PinElectricalType::TriState),
        "passive" => Ok(PinElectricalType::Passive),
        "free" => Ok(PinElectricalType::Free),
        "unspecified" => Ok(PinElectricalType::Unspecified),
        "power_in" => Ok(PinElectricalType::PowerIn),
        "power_out" => Ok(PinElectricalType::PowerOut),
        "open_collector" => Ok(PinElectricalType::OpenCollector),
        "open_emitter" => Ok(PinElectricalType::OpenEmitter),
        "no_connect" => Ok(PinElectricalType::NoConnect),
        other => Err(CoreError::Validation(format!(
            "unknown KiCad pin electrical type '{other}'"
        ))),
    }
}

const fn electrical_type_to_kicad_str(ty: PinElectricalType) -> &'static str {
    match ty {
        PinElectricalType::Input => "input",
        PinElectricalType::Output => "output",
        PinElectricalType::Bidirectional => "bidirectional",
        PinElectricalType::TriState => "tri_state",
        PinElectricalType::Passive => "passive",
        PinElectricalType::Free => "free",
        PinElectricalType::Unspecified => "unspecified",
        PinElectricalType::PowerIn => "power_in",
        PinElectricalType::PowerOut => "power_out",
        PinElectricalType::OpenCollector => "open_collector",
        PinElectricalType::OpenEmitter => "open_emitter",
        PinElectricalType::NoConnect => "no_connect",
    }
}

fn parse_at(expr: &SExpr) -> (Point, f64) {
    let Some(items) = expr.as_list() else {
        return (Point { x: 0.0, y: 0.0 }, 0.0);
    };
    let x = parse_f64_at(items, 1).unwrap_or(0.0);
    let y = parse_f64_at(items, 2).unwrap_or(0.0);
    let angle = parse_f64_at(items, 3).unwrap_or(0.0);
    (Point { x, y }, angle)
}

fn parse_xy(expr: &SExpr) -> Option<Point> {
    let items = expr.as_list()?;
    let x = parse_f64_at(items, 1)?;
    let y = parse_f64_at(items, 2)?;
    Some(Point { x, y })
}

fn parse_f64_at(items: &[SExpr], index: usize) -> Option<f64> {
    items
        .get(index)?
        .as_str()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn parse_stroke_and_fill(items: &[SExpr]) -> (Stroke, FillType) {
    let mut stroke = Stroke::default();
    let mut fill = FillType::None;
    for child in items {
        match child.tag() {
            Some("stroke") => {
                if let Some(sub) = child.as_list() {
                    for s_item in sub.get(1..).unwrap_or_default() {
                        match s_item.tag() {
                            Some("width") => {
                                if let Some(w) = s_item.as_list().and_then(|l| parse_f64_at(l, 1)) {
                                    stroke.width = w;
                                }
                            }
                            Some("type") => {
                                if let Some(t) = s_item
                                    .as_list()
                                    .and_then(|l| l.get(1))
                                    .and_then(SExpr::as_str)
                                {
                                    t.clone_into(&mut stroke.stroke_type);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Some("fill") => {
                if let Some(sub) = child.as_list() {
                    for f_item in sub.get(1..).unwrap_or_default() {
                        if f_item.tag() == Some("type")
                            && let Some(t) = f_item
                                .as_list()
                                .and_then(|l| l.get(1))
                                .and_then(SExpr::as_str)
                        {
                            fill = FillType::parse(t);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (stroke, fill)
}

fn parse_pts(items: &[SExpr]) -> Vec<Point> {
    let mut points = Vec::new();
    for child in items {
        if child.tag() == Some("pts")
            && let Some(pts) = child.as_list()
        {
            for p in pts.get(1..).unwrap_or_default() {
                if p.tag() == Some("xy")
                    && let Some(pt) = parse_xy(p)
                {
                    points.push(pt);
                }
            }
        }
    }
    points
}

fn parse_polyline(expr: &SExpr) -> Result<SymbolGraphic, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for polyline".into()))?;
    let rest = items.get(1..).unwrap_or_default();
    let points = parse_pts(rest);
    let (stroke, fill) = parse_stroke_and_fill(rest);
    Ok(SymbolGraphic::Polyline {
        points,
        stroke,
        fill,
    })
}

fn parse_bezier(expr: &SExpr) -> Result<SymbolGraphic, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for bezier".into()))?;
    let rest = items.get(1..).unwrap_or_default();
    let points = parse_pts(rest);
    let (stroke, fill) = parse_stroke_and_fill(rest);
    Ok(SymbolGraphic::Bezier {
        points,
        stroke,
        fill,
    })
}

fn parse_rectangle(expr: &SExpr) -> Result<SymbolGraphic, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for rectangle".into()))?;
    let rest = items.get(1..).unwrap_or_default();
    let mut start = Point { x: 0.0, y: 0.0 };
    let mut end = Point { x: 0.0, y: 0.0 };
    for child in rest {
        match child.tag() {
            Some("start") => {
                if let Some(pt) = parse_xy(child) {
                    start = pt;
                }
            }
            Some("end") => {
                if let Some(pt) = parse_xy(child) {
                    end = pt;
                }
            }
            _ => {}
        }
    }
    let (stroke, fill) = parse_stroke_and_fill(rest);
    Ok(SymbolGraphic::Rectangle {
        start,
        end,
        stroke,
        fill,
    })
}

fn parse_circle(expr: &SExpr) -> Result<SymbolGraphic, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for circle".into()))?;
    let rest = items.get(1..).unwrap_or_default();
    let mut center = Point { x: 0.0, y: 0.0 };
    let mut radius = 0.0;
    for child in rest {
        match child.tag() {
            Some("center") => {
                if let Some(pt) = parse_xy(child) {
                    center = pt;
                }
            }
            Some("radius") => {
                if let Some(r) = child.as_list().and_then(|l| parse_f64_at(l, 1)) {
                    radius = r;
                }
            }
            _ => {}
        }
    }
    let (stroke, fill) = parse_stroke_and_fill(rest);
    Ok(SymbolGraphic::Circle {
        center,
        radius,
        stroke,
        fill,
    })
}

fn parse_arc(expr: &SExpr) -> Result<SymbolGraphic, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for arc".into()))?;
    let rest = items.get(1..).unwrap_or_default();
    let mut start = Point { x: 0.0, y: 0.0 };
    let mut mid = Point { x: 0.0, y: 0.0 };
    let mut end = Point { x: 0.0, y: 0.0 };
    for child in rest {
        match child.tag() {
            Some("start") => {
                if let Some(pt) = parse_xy(child) {
                    start = pt;
                }
            }
            Some("mid") => {
                if let Some(pt) = parse_xy(child) {
                    mid = pt;
                }
            }
            Some("end") => {
                if let Some(pt) = parse_xy(child) {
                    end = pt;
                }
            }
            _ => {}
        }
    }
    let (stroke, fill) = parse_stroke_and_fill(rest);
    Ok(SymbolGraphic::Arc {
        start,
        mid,
        end,
        stroke,
        fill,
    })
}

fn parse_text(expr: &SExpr) -> Result<SymbolGraphic, CoreError> {
    let items = expr
        .as_list()
        .ok_or_else(|| CoreError::Validation("expected list for text".into()))?;
    let text = items
        .get(1)
        .and_then(SExpr::as_str)
        .ok_or_else(|| CoreError::Validation("text missing content".into()))?
        .to_owned();
    let mut at = Point { x: 0.0, y: 0.0 };
    let mut angle = 0.0;
    let mut font_size = (1.27, 1.27);
    for child in items.get(2..).unwrap_or_default() {
        match child.tag() {
            Some("at") => {
                let (pt, ang) = parse_at(child);
                at = pt;
                angle = ang;
            }
            Some("effects") => {
                if let Some(eff) = child.as_list() {
                    for e in eff.get(1..).unwrap_or_default() {
                        if e.tag() == Some("font")
                            && let Some(font) = e.as_list()
                        {
                            for f in font.get(1..).unwrap_or_default() {
                                if f.tag() == Some("size")
                                    && let Some(sz) = f.as_list()
                                    && let (Some(w), Some(h)) =
                                        (parse_f64_at(sz, 1), parse_f64_at(sz, 2))
                                {
                                    font_size = (w, h);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(SymbolGraphic::Text {
        text,
        at,
        angle,
        font_size,
    })
}

fn property_to_sexpr(prop: &SymbolProperty) -> SExpr {
    let mut effects = vec![
        SExpr::Atom("effects".into()),
        SExpr::List(vec![
            SExpr::Atom("font".into()),
            SExpr::List(vec![
                SExpr::Atom("size".into()),
                SExpr::Atom("1.27".into()),
                SExpr::Atom("1.27".into()),
            ]),
        ]),
    ];
    if prop.hide {
        effects.push(SExpr::List(vec![
            SExpr::Atom("hide".into()),
            SExpr::Atom("yes".into()),
        ]));
    }
    SExpr::List(vec![
        SExpr::Atom("property".into()),
        SExpr::Quoted(prop.name.clone()),
        SExpr::Quoted(prop.value.clone()),
        SExpr::List(vec![
            SExpr::Atom("at".into()),
            SExpr::Atom(fmt_f64(prop.at.x)),
            SExpr::Atom(fmt_f64(prop.at.y)),
            SExpr::Atom(fmt_f64(prop.angle)),
        ]),
        SExpr::List(effects),
    ])
}

fn stroke_to_sexpr(stroke: &Stroke) -> SExpr {
    SExpr::List(vec![
        SExpr::Atom("stroke".into()),
        SExpr::List(vec![
            SExpr::Atom("width".into()),
            SExpr::Atom(fmt_f64(stroke.width)),
        ]),
        SExpr::List(vec![
            SExpr::Atom("type".into()),
            SExpr::Atom(stroke.stroke_type.clone()),
        ]),
    ])
}

fn fill_to_sexpr(fill: FillType) -> SExpr {
    SExpr::List(vec![
        SExpr::Atom("fill".into()),
        SExpr::List(vec![
            SExpr::Atom("type".into()),
            SExpr::Atom(fill.as_kicad_str().into()),
        ]),
    ])
}

fn pts_to_sexpr(points: &[Point]) -> SExpr {
    let mut items = Vec::with_capacity(points.len() + 1);
    items.push(SExpr::Atom("pts".into()));
    for pt in points {
        items.push(SExpr::List(vec![
            SExpr::Atom("xy".into()),
            SExpr::Atom(fmt_f64(pt.x)),
            SExpr::Atom(fmt_f64(pt.y)),
        ]));
    }
    SExpr::List(items)
}

fn xy_node(tag: &str, pt: Point) -> SExpr {
    SExpr::List(vec![
        SExpr::Atom(tag.into()),
        SExpr::Atom(fmt_f64(pt.x)),
        SExpr::Atom(fmt_f64(pt.y)),
    ])
}

fn graphic_to_sexpr(graphic: &SymbolGraphic) -> SExpr {
    match graphic {
        SymbolGraphic::Polyline {
            points,
            stroke,
            fill,
        } => SExpr::List(vec![
            SExpr::Atom("polyline".into()),
            pts_to_sexpr(points),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Rectangle {
            start,
            end,
            stroke,
            fill,
        } => SExpr::List(vec![
            SExpr::Atom("rectangle".into()),
            xy_node("start", *start),
            xy_node("end", *end),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Circle {
            center,
            radius,
            stroke,
            fill,
        } => SExpr::List(vec![
            SExpr::Atom("circle".into()),
            xy_node("center", *center),
            SExpr::List(vec![
                SExpr::Atom("radius".into()),
                SExpr::Atom(fmt_f64(*radius)),
            ]),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Arc {
            start,
            mid,
            end,
            stroke,
            fill,
        } => SExpr::List(vec![
            SExpr::Atom("arc".into()),
            xy_node("start", *start),
            xy_node("mid", *mid),
            xy_node("end", *end),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Bezier {
            points,
            stroke,
            fill,
        } => SExpr::List(vec![
            SExpr::Atom("bezier".into()),
            pts_to_sexpr(points),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Text {
            text,
            at,
            angle,
            font_size,
        } => SExpr::List(vec![
            SExpr::Atom("text".into()),
            SExpr::Quoted(text.clone()),
            SExpr::List(vec![
                SExpr::Atom("at".into()),
                SExpr::Atom(fmt_f64(at.x)),
                SExpr::Atom(fmt_f64(at.y)),
                SExpr::Atom(fmt_f64(*angle)),
            ]),
            SExpr::List(vec![
                SExpr::Atom("effects".into()),
                SExpr::List(vec![
                    SExpr::Atom("font".into()),
                    SExpr::List(vec![
                        SExpr::Atom("size".into()),
                        SExpr::Atom(fmt_f64(font_size.0)),
                        SExpr::Atom(fmt_f64(font_size.1)),
                    ]),
                ]),
            ]),
        ]),
    }
}

fn pin_to_sexpr(pin: &SymbolPin) -> SExpr {
    let mut items = vec![
        SExpr::Atom("pin".into()),
        SExpr::Atom(electrical_type_to_kicad_str(pin.electrical_type).into()),
        SExpr::Atom(pin.graphic_style.0.clone()),
        SExpr::List(vec![
            SExpr::Atom("at".into()),
            SExpr::Atom(fmt_f64(pin.at.x)),
            SExpr::Atom(fmt_f64(pin.at.y)),
            SExpr::Atom(fmt_f64(pin.angle)),
        ]),
        SExpr::List(vec![
            SExpr::Atom("length".into()),
            SExpr::Atom(fmt_f64(pin.length)),
        ]),
        SExpr::List(vec![
            SExpr::Atom("name".into()),
            SExpr::Quoted(pin.name.clone()),
            SExpr::List(vec![
                SExpr::Atom("effects".into()),
                SExpr::List(vec![
                    SExpr::Atom("font".into()),
                    SExpr::List(vec![
                        SExpr::Atom("size".into()),
                        SExpr::Atom("1.27".into()),
                        SExpr::Atom("1.27".into()),
                    ]),
                ]),
            ]),
        ]),
        SExpr::List(vec![
            SExpr::Atom("number".into()),
            SExpr::Quoted(pin.number.clone()),
            SExpr::List(vec![
                SExpr::Atom("effects".into()),
                SExpr::List(vec![
                    SExpr::Atom("font".into()),
                    SExpr::List(vec![
                        SExpr::Atom("size".into()),
                        SExpr::Atom("1.27".into()),
                        SExpr::Atom("1.27".into()),
                    ]),
                ]),
            ]),
        ]),
    ];
    if pin.hide {
        items.push(SExpr::List(vec![
            SExpr::Atom("hide".into()),
            SExpr::Atom("yes".into()),
        ]));
    }
    SExpr::List(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "expected {b}, got {a}");
    }

    #[test]
    fn fill_type_parse_and_kicad_str_roundtrip() {
        for (tok, expected) in [
            ("none", FillType::None),
            ("outline", FillType::Outline),
            ("background", FillType::Background),
        ] {
            assert_eq!(FillType::parse(tok), expected);
            assert_eq!(expected.as_kicad_str(), tok);
        }
        assert_eq!(FillType::parse("unknown"), FillType::None);
    }

    #[test]
    fn parse_bool_field_and_has_hide_flag_cover_all_forms() {
        let parse = |s: &str| SExpr::parse(s).unwrap();
        assert_eq!(parse_bool_field(&parse("(in_bom yes)")), Some(true));
        assert_eq!(parse_bool_field(&parse("(in_bom true)")), Some(true));
        assert_eq!(parse_bool_field(&parse("(in_bom no)")), Some(false));
        assert_eq!(parse_bool_field(&parse("(in_bom false)")), Some(false));
        assert_eq!(parse_bool_field(&parse("(in_bom maybe)")), None);
        assert_eq!(parse_bool_field(&parse("(in_bom)")), None);

        assert!(has_hide_flag(&parse("(pin_numbers hide)")));
        assert!(has_hide_flag(&parse("(pin_numbers (hide yes))")));
        assert!(has_hide_flag(&parse("(pin_numbers (hide))")));
        assert!(!has_hide_flag(&parse("(pin_numbers (hide no))")));
        assert!(!has_hide_flag(&parse("(pin_numbers (other yes))")));
        assert!(!has_hide_flag(&parse("(pin_numbers)")));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn parse_library_flags_prefix_inheritance_and_to_sexpr_roundtrip() {
        let src = r##"
(kicad_symbol_lib
  (version 20231120)
  (generator "kicad_symbol_editor")
  (symbol "Other:AlreadyPrefixed"
    (power)
    (pin_numbers (hide yes))
    (pin_names (offset 0.508) (hide no))
    (property "Reference" "#PWR" (at 1.27 2.54 90) (hide no) (effects (font (size 1.27 1.27))))
    (property "Value" "GND" (at 0 -1.27 0) (hide yes))
    (property "Datasheet" "~" (at 0 0 0) (effects (hide yes)))
    (property "CustomProp" "hello" (at 0 0 0))
    (symbol "AlreadyPrefixed_0_1"
      (polyline
        (pts (xy 1.0 2.0) (xy 3.0 4.0))
        (stroke (width 0.508) (type dash))
        (fill (type outline))
      )
      (rectangle
        (start -2.0 3.0) (end 4.0 -5.0)
        (stroke (width 0.254) (type solid))
        (fill (type background))
      )
      (circle
        (center 1.5 -2.5) (radius 3.5)
        (stroke (width 0.127) (type dot))
        (fill (type none))
      )
      (arc
        (start 0.0 1.0) (mid 1.0 2.0) (end 2.0 1.0)
        (stroke (width 0.254) (type default))
        (fill (type outline))
      )
      (text "LBL" (at 1.27 -2.54 90) (effects (font (size 2.54 3.81))))
      (pin power_in line (at 2.54 5.08 180) (length 3.81) (name "GND") (number "1") (hide no))
    )
    (symbol "AlreadyPrefixed_1_2"
      (pin passive line (at 0 0 0) (length 2.54) (name "DEMORGAN") (number "99"))
    )
  )
  (symbol "BasePart"
    (in_bom no)
    (on_board no)
    (pin_names (hide yes))
    (property "Reference" "U" (at 0 0 0))
    (property "Value" "Base" (at 0 0 0))
    (symbol "BasePart_1_1"
      (pin passive line (at -5.08 0 0) (length 2.54) (name "IN") (number "1") (hide yes))
    )
  )
  (symbol "ChildPart"
    (extends "BasePart")
    (property "Value" "Child" (at 0 0 0))
    (symbol "ChildPart_0_1"
      (circle (center 0.5 0.5) (radius 1.0))
    )
  )
  (symbol "DefaultFlags"
    (property "Reference" "R" (at 0 0 0))
    (symbol "DefaultFlags_1_1"
      (pin passive line (at 0 0 0) (length 2.54) (name "A") (number "1"))
    )
  )
)
"##;

        let lib = SymbolLibrary::parse_with_lib_prefix(src, "MyLib").unwrap();
        assert_eq!(lib.version, 20_231_120);
        assert_eq!(lib.generator, "kicad_symbol_editor");

        // Already-qualified symbol keeps its prefix; unqualified gets "MyLib:"
        let pwr = lib.symbols.get("Other:AlreadyPrefixed").unwrap();
        assert!(pwr.is_power());
        assert_eq!(pwr.power_scope, Some(PowerScope::Unspecified));
        assert!(!pwr.in_bom);
        assert!(!pwr.on_board);
        assert!(pwr.pin_numbers_hide);
        assert_eq!(pwr.pin_names_offset, Some(0.508));
        assert!(!pwr.pin_names_hide);

        // Properties: at, angle, hide (explicit yes/no and effects hide)
        let ref_prop = pwr.properties.get("Reference").unwrap();
        approx(ref_prop.at.x, 1.27);
        approx(ref_prop.at.y, 2.54);
        approx(ref_prop.angle, 90.0);
        assert!(!ref_prop.hide);
        assert!(pwr.properties.get("Value").unwrap().hide);
        assert!(pwr.properties.get("Datasheet").unwrap().hide);

        // Graphics in unit 0
        assert_eq!(pwr.shared_graphics.len(), 5);
        match &pwr.shared_graphics[0] {
            SymbolGraphic::Polyline {
                points,
                stroke,
                fill,
            } => {
                assert_eq!(points.len(), 2);
                approx(points[0].x, 1.0);
                approx(points[1].y, 4.0);
                approx(stroke.width, 0.508);
                assert_eq!(stroke.stroke_type, "dash");
                assert_eq!(*fill, FillType::Outline);
            }
            other => panic!("expected polyline, got {other:?}"),
        }
        match &pwr.shared_graphics[1] {
            SymbolGraphic::Rectangle {
                start, end, fill, ..
            } => {
                approx(start.x, -2.0);
                approx(start.y, 3.0);
                approx(end.x, 4.0);
                approx(end.y, -5.0);
                assert_eq!(*fill, FillType::Background);
            }
            other => panic!("expected rectangle, got {other:?}"),
        }
        match &pwr.shared_graphics[2] {
            SymbolGraphic::Circle {
                center,
                radius,
                stroke,
                fill,
            } => {
                approx(center.x, 1.5);
                approx(center.y, -2.5);
                approx(*radius, 3.5);
                approx(stroke.width, 0.127);
                assert_eq!(stroke.stroke_type, "dot");
                assert_eq!(*fill, FillType::None);
            }
            other => panic!("expected circle, got {other:?}"),
        }
        match &pwr.shared_graphics[3] {
            SymbolGraphic::Arc {
                start, mid, end, ..
            } => {
                approx(start.y, 1.0);
                approx(mid.x, 1.0);
                approx(mid.y, 2.0);
                approx(end.x, 2.0);
            }
            other => panic!("expected arc, got {other:?}"),
        }
        match &pwr.shared_graphics[4] {
            SymbolGraphic::Text {
                text,
                at,
                angle,
                font_size,
            } => {
                assert_eq!(text, "LBL");
                approx(at.x, 1.27);
                approx(at.y, -2.54);
                approx(*angle, 90.0);
                approx(font_size.0, 2.54);
                approx(font_size.1, 3.81);
            }
            other => panic!("expected text, got {other:?}"),
        }

        // Unit 0 pin stays in shared_pins while Unit 1 exists; style 2 (De Morgan) ignored
        let u1 = pwr.units.get(&1).unwrap();
        assert_eq!(u1.pins.len(), 0);
        assert_eq!(pwr.shared_pins.len(), 1);
        assert_eq!(pwr.unit_pins(1).count(), 1);
        let pin = &pwr.shared_pins[0];
        assert_eq!(pin.number, "1");
        approx(pin.at.x, 2.54);
        approx(pin.at.y, 5.08);
        approx(pin.angle, 180.0);
        approx(pin.length, 3.81);
        assert!(!pin.hide);

        // Single-unit instantiate_units leaves unit name as None and includes shared pins
        let inst = pwr.instantiate_units();
        assert_eq!(inst.len(), 1);
        assert_eq!(inst[0].name, None);
        assert_eq!(inst[0].pins.len(), 1);
        assert_eq!(inst[0].pins[0].number, "1");

        // to_sexpr emits custom property once, emits _0_0 for shared_pins, _0_1 for shared_graphics,
        // omits empty _1_1, and emits pin_names when only offset is set
        let pwr_rendered = pwr.to_sexpr().to_kicad_string();
        assert!(pwr_rendered.contains("\"CustomProp\""));
        assert!(pwr_rendered.contains("_0_0"));
        assert!(pwr_rendered.contains("_0_1"));
        assert!(!pwr_rendered.contains("_1_1"));
        assert!(pwr_rendered.contains("(pin_names"));
        assert!(pwr_rendered.contains("(fill (type outline))"));
        assert!(pwr_rendered.contains("(fill (type background))"));

        // BasePart: explicit in_bom=no, on_board=no, pin_names hide=yes, empty shared_graphics
        let base = lib.symbols.get("MyLib:BasePart").unwrap();
        assert!(!base.in_bom);
        assert!(!base.on_board);
        assert!(base.pin_names_hide);
        assert_eq!(base.pin_names_offset, None);
        assert!(base.units.get(&1).unwrap().pins[0].hide);
        let base_rendered = base.to_sexpr().to_kicad_string();
        assert!(!base_rendered.contains("_0_1"));
        assert!(base_rendered.contains("(pin_names"));

        // ChildPart extends BasePart and adds shared_graphics
        let child = lib.symbols.get("MyLib:ChildPart").unwrap();
        assert_eq!(child.shared_graphics.len(), 1);
        assert_eq!(child.units.get(&1).unwrap().pins.len(), 1);

        // DefaultFlags: non-power defaults to in_bom=true, on_board=true
        let def = lib.symbols.get("MyLib:DefaultFlags").unwrap();
        assert!(!def.is_power());
        assert_eq!(def.power_scope, None);
        assert!(def.in_bom);
        assert!(def.on_board);
        assert_eq!(def.units.get(&1).unwrap().pins.len(), 1);
    }

    #[test]
    fn power_scope_and_extends_merge_rules_roundtrip() {
        let src = r##"
(kicad_symbol_lib
  (version 20241209)
  (generator "kicad_symbol_editor")
  (symbol "GlobalPwr"
    (power global)
    (in_bom yes)
    (on_board yes)
    (property "Reference" "#FLG" (at 0 1.905 0))
    (property "Value" "PWR_FLAG" (at 0 3.81 0))
    (symbol "GlobalPwr_0_0"
      (pin power_out line (at 0 0 90) (length 0) (name "") (number "1"))
    )
    (symbol "GlobalPwr_0_1"
      (polyline (pts (xy 0 0) (xy 0 1.27)))
    )
  )
  (symbol "LocalPwr"
    (power local)
    (property "Reference" "#PWR" (at 0 0 0))
    (symbol "LocalPwr_0_0"
      (pin power_in line (at 0 0 90) (length 0) (name "L") (number "1"))
    )
  )
  (symbol "ChildPreservesGlobal"
    (extends "GlobalPwr")
    (power)
    (symbol "ChildPreservesGlobal_0_0"
      (pin passive line (at 2.54 0 0) (length 0) (name "EXTRA") (number "2"))
    )
  )
  (symbol "ChildOverridesToLocal"
    (extends "GlobalPwr")
    (power local)
  )
  (symbol "NonPowerBase"
    (property "Reference" "U" (at 0 0 0))
    (symbol "NonPowerBase_1_1"
      (pin passive line (at 0 0 0) (length 2.54) (name "A") (number "1"))
    )
  )
  (symbol "ChildAddsUnspecifiedPower"
    (extends "NonPowerBase")
    (power)
  )
)
"##;

        let lib = SymbolLibrary::parse_with_lib_prefix(src, "power").unwrap();

        let global = lib.get("power:GlobalPwr").unwrap();
        assert!(global.is_power());
        assert_eq!(global.power_scope, Some(PowerScope::Global));
        assert!(global.in_bom);
        assert!(global.on_board);
        assert_eq!(global.shared_pins.len(), 1);
        assert_eq!(global.units[&1].pins.len(), 0);

        let global_sch = global
            .to_sexpr_with_lib_id("power:GlobalPwr", true)
            .to_kicad_string();
        assert!(global_sch.contains("(power global)"));
        assert!(global_sch.contains("\"GlobalPwr_0_0\""));
        assert!(global_sch.contains("\"GlobalPwr_0_1\""));
        assert!(!global_sch.contains("\"GlobalPwr_1_1\""));
        assert!(!global_sch.contains("\"power:GlobalPwr_0_0\""));

        let local = lib.get("power:LocalPwr").unwrap();
        assert_eq!(local.power_scope, Some(PowerScope::Local));
        let local_sym = local.to_sexpr().to_kicad_string();
        assert!(local_sym.contains("(power local)"));
        assert!(local_sym.contains("\"power:LocalPwr_0_0\""));

        // Child with bare (power) preserves parent's PowerScope::Global and appends shared_pins
        let preserves = lib.get("power:ChildPreservesGlobal").unwrap();
        assert_eq!(preserves.power_scope, Some(PowerScope::Global));
        assert_eq!(preserves.shared_pins.len(), 2);
        assert_eq!(preserves.unit_pins(1).count(), 2);

        // Child with explicit (power local) overrides parent's PowerScope::Global
        let overrides = lib.get("power:ChildOverridesToLocal").unwrap();
        assert_eq!(overrides.power_scope, Some(PowerScope::Local));
        assert_eq!(overrides.shared_pins.len(), 1);

        // Child with bare (power) on non-power parent sets PowerScope::Unspecified
        let adds_unspec = lib.get("power:ChildAddsUnspecifiedPower").unwrap();
        assert_eq!(adds_unspec.power_scope, Some(PowerScope::Unspecified));

        // Stripping prefix only applies when both library and part segments are non-empty.
        let empty_lib = global
            .to_sexpr_with_lib_id(":EmptyLib", true)
            .to_kicad_string();
        assert!(empty_lib.contains("\":EmptyLib_0_0\""));

        let empty_part = global
            .to_sexpr_with_lib_id("EmptyPart:", true)
            .to_kicad_string();
        assert!(empty_part.contains("\"EmptyPart:_0_0\""));
    }

    #[test]
    fn truncated_forms_return_validation_errors_without_panicking() {
        let truncated_property = r#"(kicad_symbol_lib (symbol "S" (property "Ref")))"#;
        let err =
            SymbolLibrary::parse(truncated_property).expect_err("truncated property should fail");
        assert!(
            matches!(err, CoreError::Validation(_)),
            "expected Validation error, got {err:?}"
        );

        let truncated_pin = r#"(kicad_symbol_lib (symbol "S" (symbol "S_1_1" (pin passive))))"#;
        let err = SymbolLibrary::parse(truncated_pin).expect_err("truncated pin should fail");
        assert!(
            matches!(err, CoreError::Validation(_)),
            "expected Validation error, got {err:?}"
        );

        let truncated_text = r#"(kicad_symbol_lib (symbol "S" (symbol "S_0_1" (text))))"#;
        let err = SymbolLibrary::parse(truncated_text).expect_err("truncated text should fail");
        assert!(
            matches!(err, CoreError::Validation(_)),
            "expected Validation error, got {err:?}"
        );
    }

    #[test]
    fn empty_lists_in_graphics_and_helpers_do_not_panic() {
        let empty = SExpr::List(Vec::new());
        assert!(!has_hide_flag(&empty));
        let mut raw = RawSymbol {
            name: "S".into(),
            extends: None,
            power_scope: None,
            in_bom: None,
            on_board: None,
            pin_names_offset: None,
            pin_names_hide: false,
            pin_numbers_hide: false,
            properties: BTreeMap::new(),
            shared_graphics: Vec::new(),
            shared_pins: Vec::new(),
            units: BTreeMap::new(),
        };
        parse_pin_names_flags(&empty, &mut raw);
        assert!(parse_polyline(&empty).is_ok());
        assert!(parse_bezier(&empty).is_ok());
        assert!(parse_rectangle(&empty).is_ok());
        assert!(parse_circle(&empty).is_ok());
        assert!(parse_arc(&empty).is_ok());
        assert!(parse_property(&empty).is_err());
        assert!(parse_text(&empty).is_err());
        assert!(parse_pin(&empty).is_err());
    }

    fn build_extends_chain_lib(hops: usize, ascending: bool) -> String {
        use std::fmt::Write as _;

        let mut src = String::from("(kicad_symbol_lib (version 20241209)\n");
        let total = hops + 1;
        for idx in 0..total {
            let name = if ascending {
                format!("A{idx:03}")
            } else {
                format!("Z{:03}", total - 1 - idx)
            };
            if idx == hops {
                let _ = writeln!(
                    src,
                    "  (symbol \"{name}\" (property \"Reference\" \"U\") (symbol \"{name}_1_1\" (pin passive line (at 0 0 0) (length 2.54) (name \"P\") (number \"1\"))))"
                );
            } else {
                let parent = if ascending {
                    format!("A{:03}", idx + 1)
                } else {
                    format!("Z{:03}", total - 2 - idx)
                };
                let _ = writeln!(src, "  (symbol \"{name}\" (extends \"{parent}\"))");
            }
        }
        src.push_str(")\n");
        src
    }

    #[test]
    fn extends_depth_limit_is_enforced_deterministically_in_both_orderings() {
        crate::proptest_support::run_with_2mib_stack(|| {
            for ascending in [true, false] {
                let at_limit = build_extends_chain_lib(MAX_EXTENDS_DEPTH, ascending);
                let lib = SymbolLibrary::parse(&at_limit)
                    .expect("extends chain at MAX_EXTENDS_DEPTH hops should succeed");
                assert_eq!(lib.symbols.len(), MAX_EXTENDS_DEPTH + 1);

                let over_limit = build_extends_chain_lib(MAX_EXTENDS_DEPTH + 1, ascending);
                let err = SymbolLibrary::parse(&over_limit)
                    .expect_err("extends chain above MAX_EXTENDS_DEPTH hops should fail");
                assert!(
                    matches!(err, CoreError::Validation(_)),
                    "expected Validation error, got {err:?}"
                );
            }
        });
    }

    #[test]
    fn extends_deep_chains_cycles_and_nested_sexprs_fail_on_2mib_stack() {
        crate::proptest_support::run_with_2mib_stack(|| {
            for ascending in [true, false] {
                let deep = build_extends_chain_lib(500, ascending);
                let err =
                    SymbolLibrary::parse(&deep).expect_err("500-hop extends chain should fail");
                assert!(
                    matches!(err, CoreError::Validation(_)),
                    "expected Validation error for 500-hop extends chain, got {err:?}"
                );
            }

            let self_cycle =
                r#"(kicad_symbol_lib (version 20241209) (symbol "Loop" (extends "Loop")))"#;
            assert!(matches!(
                SymbolLibrary::parse(self_cycle),
                Err(CoreError::Validation(_))
            ));

            let two_cycle = r#"(kicad_symbol_lib (version 20241209) (symbol "A" (extends "B")) (symbol "B" (extends "A")))"#;
            assert!(matches!(
                SymbolLibrary::parse(two_cycle),
                Err(CoreError::Validation(_))
            ));

            let nested_sexpr = format!(
                "(kicad_symbol_lib (version 20241209) {}{})",
                "(".repeat(500),
                ")".repeat(500)
            );
            assert!(matches!(
                SymbolLibrary::parse(&nested_sexpr),
                Err(CoreError::Validation(_))
            ));
        });
    }

    #[test]
    fn non_finite_floats_fall_back_to_defaults() {
        let src = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "NonFinite"
    (pin_names (offset NaN))
    (property "Reference" "U" (at inf -inf NaN))
    (symbol "NonFinite_1_1"
      (pin passive line (at NaN inf -inf) (length inf) (name "A") (number "1"))
    )
  )
)
"#;
        let lib = SymbolLibrary::parse(src).unwrap();
        let sym = lib.get("NonFinite").unwrap();
        assert_eq!(sym.pin_names_offset, None);

        let prop = sym.properties.get("Reference").unwrap();
        approx(prop.at.x, 0.0);
        approx(prop.at.y, 0.0);
        approx(prop.angle, 0.0);

        let pin = &sym.units[&1].pins[0];
        approx(pin.at.x, 0.0);
        approx(pin.at.y, 0.0);
        approx(pin.angle, 0.0);
        approx(pin.length, 2.54);
    }

    #[test]
    fn parse_partial_skips_malformed_symbols_and_loads_valid_ones() {
        let src = r#"
(kicad_symbol_lib
  (version 20241209)
  (generator "kicad_symbol_editor")
  (symbol "GoodPart"
    (property "Reference" "R" (at 0 0 0))
    (symbol "GoodPart_1_1"
      (pin passive line (at 0 0 0) (length 2.54) (name "1") (number "1"))
    )
  )
  (symbol "BadProp"
    (property "Reference")
  )
  (symbol "BadPin"
    (symbol "BadPin_1_1" (pin passive))
  )
  (symbol "BadText"
    (symbol "BadText_0_1" (text))
  )
  (symbol "BadSub"
    (symbol "BadSub_not_a_unit")
  )
)
"#;
        // Strict mode still fails.
        assert!(SymbolLibrary::parse(src).is_err());

        let partial = SymbolLibrary::parse_with_lib_prefix_partial(src, "Vendor").unwrap();
        assert!(partial.library.get("Vendor:GoodPart").is_some());
        assert_eq!(partial.library.symbols.len(), 1);

        for broken in [
            "Vendor:BadProp",
            "Vendor:BadPin",
            "Vendor:BadText",
            "Vendor:BadSub",
        ] {
            assert!(
                partial.failure_reason(broken).is_some(),
                "expected failure_reason for {broken}"
            );
            assert!(partial.diagnostics.iter().any(|d| {
                d.symbol_id == broken && d.kind == SymbolDiagnosticKind::SkippedMalformed
            }));
        }
        assert_eq!(partial.failure_reason("Vendor:GoodPart"), None);
        assert_eq!(partial.failure_reason("Vendor:Missing"), None);
    }

    #[test]
    fn parse_partial_rejects_raw_sexpr_syntax_errors() {
        let broken_syntax = r#"(kicad_symbol_lib (symbol "A" (property "Ref" "U"))"#;
        assert!(SymbolLibrary::parse_partial(broken_syntax).is_err());

        let wrong_root = r#"(not_a_symbol_lib (symbol "A"))"#;
        assert!(SymbolLibrary::parse_partial(wrong_root).is_err());
    }

    #[test]
    fn parse_partial_attributes_transitive_extends_to_malformed_parent() {
        let src = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "AA_GrandChild" (extends "MidChild"))
  (symbol "MidChild" (extends "BrokenParent"))
  (symbol "Z_GrandChild" (extends "MidChild"))
  (symbol "BrokenParent" (property "Reference"))
)
"#;
        let partial = SymbolLibrary::parse_with_lib_prefix_partial(src, "Lib").unwrap();
        assert!(partial.library.symbols.is_empty());

        for sym in ["Lib:AA_GrandChild", "Lib:MidChild", "Lib:Z_GrandChild"] {
            let reason = partial
                .failure_reason(sym)
                .unwrap_or_else(|| panic!("expected failure for {sym}"));
            assert!(
                reason.contains("extends malformed symbol 'BrokenParent'"),
                "unexpected reason for {sym}: {reason}"
            );
        }
    }

    #[test]
    fn parse_partial_tags_unnamed_symbol_without_lib_prefix() {
        let src = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "First" (property "Reference" "U" (at 0 0 0)))
  (symbol (property "Reference" "U" (at 0 0 0)))
  (symbol)
)
"#;
        let partial = SymbolLibrary::parse_with_lib_prefix_partial(src, "Vendor").unwrap();
        assert!(partial.library.get("Vendor:First").is_some());
        assert!(partial.diagnostics.iter().any(|d| {
            d.symbol_id == "<unnamed #2>"
                && d.kind == SymbolDiagnosticKind::SkippedMalformed
                && d.message == "symbol missing name"
        }));
        assert!(partial.diagnostics.iter().any(|d| {
            d.symbol_id == "<unnamed #3>"
                && d.kind == SymbolDiagnosticKind::SkippedMalformed
                && d.message == "symbol missing name"
        }));
    }

    #[test]
    fn parse_partial_handles_duplicate_symbol_names_last_write_wins() {
        // 1. Malformed then valid: loads valid, emits both SkippedMalformed and DuplicateSymbol,
        //    and failure_reason is None.
        let malformed_then_valid = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "Dup" (property "Reference"))
  (symbol "Dup" (property "Reference" "R" (at 0 0 0)) (property "Value" "SECOND" (at 0 0 0)))
)
"#;
        let partial = SymbolLibrary::parse_partial(malformed_then_valid).unwrap();
        let sym = partial
            .library
            .get("Dup")
            .expect("later valid Dup must load");
        assert_eq!(sym.property_value("Value"), Some("SECOND"));
        assert_eq!(partial.failure_reason("Dup"), None);
        assert!(
            partial.diagnostics.iter().any(|d| {
                d.symbol_id == "Dup" && d.kind == SymbolDiagnosticKind::SkippedMalformed
            })
        );
        assert!(
            partial.diagnostics.iter().any(|d| {
                d.symbol_id == "Dup" && d.kind == SymbolDiagnosticKind::DuplicateSymbol
            })
        );

        // 2. Valid then malformed: fails final lookup, emits DuplicateSymbol and SkippedMalformed.
        let valid_then_malformed = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "Dup" (property "Reference" "R" (at 0 0 0)))
  (symbol "Dup" (property "Reference"))
)
"#;
        let partial = SymbolLibrary::parse_partial(valid_then_malformed).unwrap();
        assert!(partial.library.get("Dup").is_none());
        assert!(partial.failure_reason("Dup").is_some());
        assert!(
            partial.diagnostics.iter().any(|d| {
                d.symbol_id == "Dup" && d.kind == SymbolDiagnosticKind::DuplicateSymbol
            })
        );

        // 3. Bare vs. pre-qualified collision under lib_prefix.
        let bare_vs_prefixed = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "Part" (property "Reference" "U" (at 0 0 0)))
  (symbol "Vendor:Part" (property "Reference"))
)
"#;
        let partial =
            SymbolLibrary::parse_with_lib_prefix_partial(bare_vs_prefixed, "Vendor").unwrap();
        assert!(partial.library.get("Vendor:Part").is_none());
        assert!(partial.failure_reason("Vendor:Part").is_some());
        assert!(partial.diagnostics.iter().any(|d| {
            d.symbol_id == "Vendor:Part" && d.kind == SymbolDiagnosticKind::DuplicateSymbol
        }));

        // 4. Valid bare definition supersedes earlier valid pre-qualified definition under lib_prefix.
        let prefixed_then_bare_valid = r#"
(kicad_symbol_lib
  (version 20241209)
  (symbol "Vendor:Part" (property "Reference" "U" (at 0 0 0)))
  (symbol "Part" (property "Reference" "IC" (at 0 0 0)))
)
"#;
        let partial =
            SymbolLibrary::parse_with_lib_prefix_partial(prefixed_then_bare_valid, "Vendor")
                .unwrap();
        let winning = partial
            .library
            .get("Vendor:Part")
            .expect("later valid bare definition must win");
        assert_eq!(winning.property_value("Reference"), Some("IC"));
        assert!(partial.diagnostics.iter().any(|d| {
            d.symbol_id == "Vendor:Part" && d.kind == SymbolDiagnosticKind::DuplicateSymbol
        }));
    }

    #[test]
    fn symbol_diagnostic_kind_as_str_returns_snake_case_labels() {
        assert_eq!(
            SymbolDiagnosticKind::SkippedMalformed.as_str(),
            "skipped_malformed"
        );
        assert_eq!(
            SymbolDiagnosticKind::DuplicateSymbol.as_str(),
            "duplicate_symbol"
        );
    }

    #[test]
    fn unit_number_to_label_maps_alphabet_and_numeric_fallbacks() {
        assert_eq!(unit_number_to_label(0), "0");
        assert_eq!(unit_number_to_label(1), "A");
        assert_eq!(unit_number_to_label(26), "Z");
        assert_eq!(unit_number_to_label(27), "27");
    }

    mod proptests {
        use std::fmt::Write as _;

        use proptest::prelude::*;

        use super::*;
        use crate::proptest_support::{adversarial_sexpr_string, arb_utf8_string, proptest_config};

        fn sym_atom() -> impl Strategy<Value = String> {
            prop::sample::select(vec![
                "0",
                "-1",
                "2.54",
                "NaN",
                "inf",
                "-inf",
                "1e309",
                "line",
                "passive",
                "input",
                "output",
                "power_in",
                "unknown_type",
                "yes",
                "no",
                "\"A\"",
                "\"\"",
                "\"1\"",
                "(at 0 0 0)",
                "(length 2.54)",
                "(name \"P\")",
                "(number \"1\")",
                "(pts (xy 0 0))",
                "()",
            ])
            .prop_map(str::to_owned)
        }

        fn tagged_child() -> impl Strategy<Value = String> {
            let tag = prop::sample::select(vec![
                "pin",
                "property",
                "polyline",
                "rectangle",
                "circle",
                "arc",
                "bezier",
                "text",
            ]);
            (tag, prop::collection::vec(sym_atom(), 0..=6)).prop_map(|(tag, args)| {
                if args.is_empty() {
                    format!("({tag})")
                } else {
                    format!("({tag} {})", args.join(" "))
                }
            })
        }

        fn sub_symbol_suffix() -> impl Strategy<Value = &'static str> {
            prop::sample::select(vec![
                "_0_0",
                "_0_1",
                "_1_1",
                "_1_2",
                "_4294967296_1",
                "___",
                "__1",
                "",
            ])
        }

        fn structured_kicad_sym() -> impl Strategy<Value = String> {
            let symbol_spec = (
                0usize..8,
                prop::option::of(0usize..10),
                sub_symbol_suffix(),
                prop::collection::vec(tagged_child(), 0..=4),
            );
            prop::collection::vec(symbol_spec, 1..=8).prop_map(|specs| {
                let mut out = String::from("(kicad_symbol_lib (version 20241209)\n");
                for (idx, (id, extends_target, suffix, children)) in specs.into_iter().enumerate() {
                    let name = format!("S{id}");
                    let _ = write!(out, "  (symbol \"{name}\"");
                    if let Some(parent) = extends_target {
                        let _ = write!(out, " (extends \"S{parent}\")");
                    }
                    let _ = write!(out, " (symbol \"{name}{suffix}\"");
                    for child in children {
                        let _ = write!(out, " {child}");
                    }
                    let _ = writeln!(out, ") ; sym {idx}\n  )");
                }
                out.push_str(")\n");
                out
            })
        }

        proptest! {
            #![proptest_config(proptest_config())]

            #[test]
            fn symbol_library_parse_arbitrary_never_panics(
                input in arb_utf8_string(),
                lib_name in arb_utf8_string(),
            ) {
                let _ = SymbolLibrary::parse(&input);
                let _ = SymbolLibrary::parse_with_lib_prefix(&input, &lib_name);
            }

            #[test]
            fn symbol_library_parse_adversarial_sexpr_never_panics(
                input in adversarial_sexpr_string(),
                lib_name in adversarial_sexpr_string(),
            ) {
                let _ = SymbolLibrary::parse(&input);
                let _ = SymbolLibrary::parse_with_lib_prefix(&input, &lib_name);
            }

            #[test]
            fn symbol_library_parse_structured_never_panics(
                src in structured_kicad_sym(),
                lib_name in prop::sample::select(vec!["", "Device", "power", "a:b", "../x"]),
            ) {
                let _ = SymbolLibrary::parse(&src);
                let _ = SymbolLibrary::parse_with_lib_prefix(&src, lib_name);
            }
        }
    }
}
