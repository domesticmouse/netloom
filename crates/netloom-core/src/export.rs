//! Deterministic KiCad 10 `.net` (version E) S-expression netlist exporter,
//! flattened `.kicad_sch` schematic exporter, and 4-column JLCPCB SMD assembly BOM CSV exporter
//! (ADR-0001).
//!
//! Deleting or mutating `<board>.layout.yaml` never changes netlist connectivity or BOM output,
//! `.kicad_sch` honors `<board>.layout.yaml` with a deterministic grid/block auto-layout fallback,
//! and non-electrical **Review Pins** are strictly excluded from all exports.

mod schematic;

pub use schematic::{KICAD_SCH_VERSION, SchematicStats, render_kicad_schematic};

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use crate::error::CoreError;
use crate::model::{AssemblyBucket, Circuit, Component, PinElectricalType, PinState, SheetLayout};
use crate::persistence::atomic_write;
use crate::protocol::{ExportArtifactKind, ExportResult, ExportedArtifact};
use crate::symbol::sexpr::SExpr;
use crate::symbol::{SymbolDefinition, SymbolLibrary};

/// Exact 4-column JLCPCB PCBA BOM CSV header.
pub const JLCPCB_BOM_HEADER: &str = "Comment,Designator,Footprint,LCSC Part #";

/// Export target selection flags for [`export_to_dir`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Export deterministic KiCad 10 netlist (`.net`, version E).
    pub net: bool,
    /// Export flattened KiCad 10 schematic (`.kicad_sch`).
    pub sch: bool,
    /// Export 4-column JLCPCB SMD assembly BOM CSV.
    pub bom: bool,
}

impl ExportOptions {
    /// Resolves effective export targets.
    ///
    /// When all three flags are `false`, defaults to exporting all three handoff formats:
    /// `.net`, `.kicad_sch`, and JLCPCB BOM CSV.
    pub const fn resolve(self) -> (bool, bool, bool) {
        if !self.net && !self.sch && !self.bom {
            (true, true, true)
        } else {
            (self.net, self.sch, self.bom)
        }
    }
}

/// Summary counts returned alongside a rendered KiCad 10 `.net` netlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetlistStats {
    /// Number of physical Components emitted in `(components ...)`.
    pub component_count: usize,
    /// Number of connected Nets emitted in `(nets ...)`.
    pub net_count: usize,
}

/// Summary counts returned alongside a rendered 4-column JLCPCB BOM CSV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BomStats {
    /// Number of grouped BOM rows emitted (excluding header).
    pub row_count: usize,
    /// Total physical SMD component placements across all BOM rows.
    pub placement_count: usize,
}

/// Exports requested KiCad 10 handoff artifacts atomically into `out_dir`.
///
/// - `.net` and JLCPCB BOM CSV are derived strictly from the layout-free `circuit` (and `symbols`
///   lockfile metadata for `.net` `libparts`).
/// - `.kicad_sch` embeds flattened `lib_symbols` from `symbols` and places Units using `layout`
///   when present, falling back to a deterministic grid/block auto-layout when absent or incomplete.
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if `board_stem` is not a safe path segment, or
/// [`CoreError::Io`] if creating `out_dir` or atomically writing any artifact fails.
pub fn export_to_dir(
    circuit: &Circuit,
    symbols: &SymbolLibrary,
    layout: Option<&SheetLayout>,
    board_stem: &str,
    out_dir: &Path,
    options: ExportOptions,
) -> Result<ExportResult, CoreError> {
    let (want_net, want_sch, want_bom) = options.resolve();

    let stem = resolve_board_stem(board_stem, &circuit.name)?;
    let source_name = format!("{stem}.circuit.yaml");

    let mut artifacts = Vec::new();
    let mut netlist_components = None;
    let mut netlist_nets = None;
    let mut schematic_units = None;
    let mut schematic_pwr_flags = None;
    let mut schematic_no_connects = None;
    let mut bom_rows = None;
    let mut bom_placements = None;

    if want_net {
        let (netlist_text, stats) = render_kicad_netlist(circuit, symbols, &source_name);
        let net_path = out_dir.join(format!("{stem}.net"));
        atomic_write(&net_path, netlist_text.as_bytes())?;
        artifacts.push(ExportedArtifact {
            kind: ExportArtifactKind::Netlist,
            path: net_path.to_string_lossy().into_owned(),
            bytes: netlist_text.len(),
        });
        netlist_components = Some(stats.component_count);
        netlist_nets = Some(stats.net_count);
    }

    if want_sch {
        let (sch_text, stats) = render_kicad_schematic(circuit, symbols, layout, &stem);
        let sch_path = out_dir.join(format!("{stem}.kicad_sch"));
        atomic_write(&sch_path, sch_text.as_bytes())?;
        artifacts.push(ExportedArtifact {
            kind: ExportArtifactKind::Schematic,
            path: sch_path.to_string_lossy().into_owned(),
            bytes: sch_text.len(),
        });
        schematic_units = Some(stats.unit_count);
        schematic_pwr_flags = Some(stats.pwr_flag_count);
        schematic_no_connects = Some(stats.no_connect_count);
    }

    if want_bom {
        let (bom_text, stats) = render_jlcpcb_bom_csv(circuit);
        let bom_path = out_dir.join(format!("{stem}_jlcpcb_bom.csv"));
        atomic_write(&bom_path, bom_text.as_bytes())?;
        artifacts.push(ExportedArtifact {
            kind: ExportArtifactKind::JlcpcbBom,
            path: bom_path.to_string_lossy().into_owned(),
            bytes: bom_text.len(),
        });
        bom_rows = Some(stats.row_count);
        bom_placements = Some(stats.placement_count);
    }

    Ok(ExportResult {
        out_dir: out_dir.to_string_lossy().into_owned(),
        artifacts,
        netlist_components,
        netlist_nets,
        schematic_units,
        schematic_pwr_flags,
        schematic_no_connects,
        bom_rows,
        bom_placements,
    })
}

/// Renders a deterministic KiCad 10 `.net` (version E) S-expression netlist directly from
/// the layout-free `Circuit` model.
///
/// - Emits `(export (version "E") (design ...) (components ...) (libparts ...) (libraries) (nets ...))`.
/// - Excludes virtual `#PWR*` / `#FLG*` symbols and all Review Pins.
/// - Emits `dnp` and `exclude_from_bom` properties for `AssemblyBucket::Dnp` Components.
/// - Preserves 100% pin/net connectivity fidelity with deterministic natural ordering.
pub fn render_kicad_netlist(
    circuit: &Circuit,
    symbols: &SymbolLibrary,
    source_name: &str,
) -> (String, NetlistStats) {
    let mut physical_components: Vec<&Component> = circuit
        .components
        .iter()
        .filter(|comp| !is_virtual_refdes(&comp.refdes))
        .collect();
    physical_components
        .sort_by(|a, b| cmp_natural(&a.refdes, &b.refdes).then_with(|| a.id.cmp(&b.id)));

    let design = build_design_expr(circuit, source_name);
    let components_expr = build_components_expr(&physical_components, symbols, source_name);
    let libparts_expr = build_libparts_expr(&physical_components, symbols);
    let libraries_expr = list(vec![atom("libraries")]);
    let (nets_expr, net_count) = build_nets_expr(circuit, &physical_components);

    let root = list(vec![
        atom("export"),
        kv_quoted("version", "E"),
        design,
        components_expr,
        libparts_expr,
        libraries_expr,
        nets_expr,
    ]);

    let stats = NetlistStats {
        component_count: physical_components.len(),
        net_count,
    };
    (root.to_kicad_string(), stats)
}

/// Renders a deterministic 4-column JLCPCB SMD assembly BOM CSV directly from the
/// layout-free `Circuit` model.
///
/// - Exact header: `Comment,Designator,Footprint,LCSC Part #`.
/// - Includes `basic_smd` and `extended_smd` Components with a non-empty LCSC part number.
/// - Strictly excludes `manual_tht`, `dnp`, virtual `#*` symbols, and all Review Pins.
/// - Groups by `(value, footprint_without_lib_prefix, lcsc)` with natural designator sorting.
pub fn render_jlcpcb_bom_csv(circuit: &Circuit) -> (String, BomStats) {
    let mut grouped: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();

    for comp in &circuit.components {
        if is_virtual_refdes(&comp.refdes) {
            continue;
        }
        if !matches!(
            comp.assembly_bucket,
            AssemblyBucket::BasicSmd | AssemblyBucket::ExtendedSmd
        ) {
            continue;
        }
        let Some(lcsc) = non_empty_trimmed(comp.sourcing.lcsc.as_deref()) else {
            continue;
        };
        let footprint = strip_footprint_lib_prefix(comp.footprint.as_deref());
        let key = (comp.value.clone(), footprint, lcsc.to_owned());
        grouped.entry(key).or_default().push(comp.refdes.clone());
    }

    let mut rows: Vec<BomRow> = grouped
        .into_iter()
        .map(|((comment, footprint, lcsc), mut designators)| {
            designators.sort_by(|a, b| cmp_natural(a, b));
            BomRow {
                comment,
                designators,
                footprint,
                lcsc,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        cmp_natural(&a.designators[0], &b.designators[0])
            .then_with(|| a.lcsc.cmp(&b.lcsc))
            .then_with(|| a.comment.cmp(&b.comment))
            .then_with(|| a.footprint.cmp(&b.footprint))
    });

    let mut out = String::from(JLCPCB_BOM_HEADER);
    out.push('\n');
    let mut placement_count = 0;

    for row in &rows {
        placement_count += row.designators.len();
        let designators = row.designators.join(", ");
        let _ = writeln!(
            out,
            "{},{},{},{}",
            csv_escape(&row.comment),
            csv_escape(&designators),
            csv_escape(&row.footprint),
            csv_escape(&row.lcsc),
        );
    }

    let stats = BomStats {
        row_count: rows.len(),
        placement_count,
    };
    (out, stats)
}

struct BomRow {
    comment: String,
    designators: Vec<String>,
    footprint: String,
    lcsc: String,
}

fn build_design_expr(circuit: &Circuit, source_name: &str) -> SExpr {
    list(vec![
        atom("design"),
        kv_quoted("source", source_name),
        kv_quoted("date", ""),
        kv_quoted("tool", "netloom"),
        list(vec![
            atom("sheet"),
            kv_quoted("number", "1"),
            kv_quoted("name", "/"),
            kv_quoted("tstamps", "/"),
            list(vec![
                atom("title_block"),
                kv_quoted("title", &circuit.name),
                kv_quoted("company", ""),
                kv_quoted("rev", ""),
                kv_quoted("date", ""),
                kv_quoted("source", source_name),
            ]),
        ]),
    ])
}

fn build_components_expr(
    components: &[&Component],
    symbols: &SymbolLibrary,
    source_name: &str,
) -> SExpr {
    let mut items = Vec::with_capacity(components.len() + 1);
    items.push(atom("components"));

    for comp in components {
        items.push(build_comp_expr(comp, symbols, source_name));
    }

    list(items)
}

fn build_comp_expr(comp: &Component, symbols: &SymbolLibrary, source_name: &str) -> SExpr {
    let (lib_name, part_name) = split_symbol_id(&comp.symbol_id);
    let sym_def = symbols.get(&comp.symbol_id);
    let footprint = comp.footprint.as_deref().unwrap_or("");
    let datasheet = resolve_component_datasheet(comp, sym_def);
    let description = sym_def
        .and_then(|s| s.property_value("Description"))
        .unwrap_or("");
    let custom_fields = collect_component_custom_fields(comp);

    let mut field_items = vec![
        atom("fields"),
        field_expr("Footprint", footprint),
        field_expr("Datasheet", datasheet),
        field_expr("Description", description),
    ];
    for (name, value) in &custom_fields {
        field_items.push(field_expr(name, value));
    }

    let mut libsource_items = vec![
        atom("libsource"),
        kv_quoted("lib", lib_name),
        kv_quoted("part", part_name),
    ];
    if !description.is_empty() {
        libsource_items.push(kv_quoted("description", description));
    }

    let mut comp_items = vec![
        atom("comp"),
        kv_quoted("ref", &comp.refdes),
        kv_quoted("value", &comp.value),
        kv_quoted("footprint", footprint),
        kv_quoted("datasheet", datasheet),
        list(field_items),
        list(libsource_items),
    ];

    for (name, value) in &custom_fields {
        comp_items.push(property_kv_expr(name, value));
    }

    if comp.assembly_bucket == AssemblyBucket::Dnp {
        comp_items.push(property_flag_expr("dnp"));
        comp_items.push(property_flag_expr("exclude_from_bom"));
    }

    comp_items.push(property_kv_expr("Sheetname", "Root"));
    comp_items.push(property_kv_expr("Sheetfile", source_name));
    comp_items.push(list(vec![
        atom("sheetpath"),
        kv_quoted("names", "/"),
        kv_quoted("tstamps", "/"),
    ]));
    comp_items.push(kv_quoted("tstamps", &deterministic_uuid(&comp.id)));

    list(comp_items)
}

struct LibPartEntry<'a> {
    symbol_id: &'a str,
    ref_prefix: String,
    pins: BTreeMap<String, (String, PinElectricalType)>,
}

fn build_libparts_expr(components: &[&Component], symbols: &SymbolLibrary) -> SExpr {
    let mut entries: BTreeMap<(String, String), LibPartEntry<'_>> = BTreeMap::new();

    for comp in components {
        let (lib_name, part_name) = split_symbol_id(&comp.symbol_id);
        let key = (lib_name.to_owned(), part_name.to_owned());
        let entry = entries.entry(key).or_insert_with(|| LibPartEntry {
            symbol_id: &comp.symbol_id,
            ref_prefix: refdes_prefix(&comp.refdes),
            pins: BTreeMap::new(),
        });

        for unit in &comp.units {
            for pin in &unit.pins {
                entry
                    .pins
                    .entry(pin.number.clone())
                    .or_insert_with(|| (pin.name.clone(), pin.electrical_type));
            }
        }
    }

    let mut items = Vec::with_capacity(entries.len() + 1);
    items.push(atom("libparts"));

    for ((lib_name, part_name), mut entry) in entries {
        let sym_def = symbols.get(entry.symbol_id);
        if let Some(def) = sym_def {
            for unit in def.units.values() {
                for pin in &unit.pins {
                    entry
                        .pins
                        .entry(pin.number.clone())
                        .or_insert_with(|| (pin.name.clone(), pin.electrical_type));
                }
            }
            for pin in &def.shared_pins {
                entry
                    .pins
                    .entry(pin.number.clone())
                    .or_insert_with(|| (pin.name.clone(), pin.electrical_type));
            }
        }

        let description = sym_def
            .and_then(|s| s.property_value("Description"))
            .unwrap_or("");
        let docs = sym_def
            .and_then(|s| s.property_value("Datasheet"))
            .unwrap_or("~");
        let ref_prefix = sym_def
            .and_then(|s| s.property_value("Reference"))
            .filter(|s| !s.is_empty())
            .unwrap_or(&entry.ref_prefix);

        let mut libpart_items = vec![
            atom("libpart"),
            kv_quoted("lib", &lib_name),
            kv_quoted("part", &part_name),
            kv_quoted("description", description),
            kv_quoted("docs", docs),
        ];

        if let Some(fp_filters) = sym_def
            .and_then(|s| s.property_value("ki_fp_filters"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut fp_items = vec![atom("footprints")];
            for fp in fp_filters.split_whitespace() {
                fp_items.push(kv_quoted("fp", fp));
            }
            libpart_items.push(list(fp_items));
        }

        libpart_items.push(list(vec![
            atom("fields"),
            field_expr("Reference", ref_prefix),
            field_expr("Value", &part_name),
            field_expr("Footprint", ""),
            field_expr("Datasheet", docs),
            field_expr("Description", description),
        ]));

        let mut sorted_pins: Vec<(String, String, PinElectricalType)> = entry
            .pins
            .into_iter()
            .map(|(num, (name, etype))| (num, name, etype))
            .collect();
        sorted_pins.sort_by(|a, b| cmp_natural(&a.0, &b.0));

        let mut pin_items = Vec::with_capacity(sorted_pins.len() + 1);
        pin_items.push(atom("pins"));
        for (num, name, etype) in sorted_pins {
            pin_items.push(list(vec![
                atom("pin"),
                kv_quoted("num", &num),
                kv_quoted("name", &name),
                kv_quoted("type", etype.as_str()),
            ]));
        }
        libpart_items.push(list(pin_items));

        items.push(list(libpart_items));
    }

    list(items)
}

struct NetNode<'a> {
    refdes: &'a str,
    pin_number: &'a str,
    pin_name: &'a str,
    electrical_type: PinElectricalType,
}

fn build_nets_expr(circuit: &Circuit, components: &[&Component]) -> (SExpr, usize) {
    let net_classes: HashMap<&str, &str> = circuit
        .nets
        .iter()
        .filter_map(|net| Some((net.name.as_str(), net.net_class.as_deref()?)))
        .collect();

    let mut grouped: BTreeMap<&str, Vec<NetNode<'_>>> = BTreeMap::new();

    for comp in components {
        for unit in &comp.units {
            for pin in &unit.pins {
                if let PinState::Connected { net } = &pin.state {
                    grouped.entry(net.as_str()).or_default().push(NetNode {
                        refdes: &comp.refdes,
                        pin_number: &pin.number,
                        pin_name: &pin.name,
                        electrical_type: pin.electrical_type,
                    });
                }
            }
        }
    }

    let net_count = grouped.len();
    let mut items = Vec::with_capacity(net_count + 1);
    items.push(atom("nets"));

    for (idx, (net_name, mut nodes)) in grouped.into_iter().enumerate() {
        nodes.sort_by(|a, b| {
            cmp_natural(a.refdes, b.refdes).then_with(|| cmp_natural(a.pin_number, b.pin_number))
        });

        let code = (idx + 1).to_string();
        let net_class = net_classes.get(net_name).copied().unwrap_or("Default");

        let mut net_items = Vec::with_capacity(nodes.len() + 4);
        net_items.push(atom("net"));
        net_items.push(kv_quoted("code", &code));
        net_items.push(kv_quoted("name", net_name));
        net_items.push(kv_quoted("class", net_class));

        for node in nodes {
            let mut node_items = vec![
                atom("node"),
                kv_quoted("ref", node.refdes),
                kv_quoted("pin", node.pin_number),
            ];
            if !node.pin_name.is_empty() {
                node_items.push(kv_quoted("pinfunction", node.pin_name));
            }
            node_items.push(kv_quoted("pintype", node.electrical_type.as_str()));
            net_items.push(list(node_items));
        }

        items.push(list(net_items));
    }

    (list(items), net_count)
}

fn collect_component_custom_fields(comp: &Component) -> Vec<(&'static str, &str)> {
    let mut fields = vec![
        ("JLCPCB_Class", jlcpcb_class_label(comp.assembly_bucket)),
        ("Assembly_Bucket", comp.assembly_bucket.as_str()),
    ];

    let optional = [
        ("LCSC", comp.sourcing.lcsc.as_deref()),
        ("MPN", comp.sourcing.mpn.as_deref()),
        ("Manufacturer", comp.sourcing.manufacturer.as_deref()),
        ("Vendor", comp.sourcing.vendor.as_deref()),
        ("Vendor_SKU", comp.sourcing.vendor_sku.as_deref()),
        ("Product_URL", comp.sourcing.product_url.as_deref()),
        ("Notes", comp.sourcing.notes.as_deref()),
    ];

    for (key, value) in optional {
        if let Some(trimmed) = non_empty_trimmed(value) {
            fields.push((key, trimmed));
        }
    }

    fields
}

const fn jlcpcb_class_label(bucket: AssemblyBucket) -> &'static str {
    match bucket {
        AssemblyBucket::BasicSmd => "Basic",
        AssemblyBucket::ExtendedSmd => "Extended",
        AssemblyBucket::ManualTht => "Manual THT",
        AssemblyBucket::Dnp => "DNP",
    }
}

fn resolve_component_datasheet<'a>(
    comp: &'a Component,
    sym_def: Option<&'a SymbolDefinition>,
) -> &'a str {
    non_empty_trimmed(comp.sourcing.datasheet_url.as_deref())
        .or_else(|| non_empty_trimmed(comp.sourcing.datasheet_path.as_deref()))
        .or_else(|| sym_def.and_then(|s| non_empty_trimmed(s.property_value("Datasheet"))))
        .unwrap_or("~")
}

fn split_symbol_id(symbol_id: &str) -> (&str, &str) {
    match symbol_id.split_once(':') {
        Some((lib, part)) if !lib.is_empty() && !part.is_empty() => (lib, part),
        _ => ("Netloom", symbol_id),
    }
}

fn strip_footprint_lib_prefix(footprint: Option<&str>) -> String {
    let Some(fp) = non_empty_trimmed(footprint) else {
        return String::new();
    };
    match fp.split_once(':') {
        Some((_, name)) => name.trim().to_owned(),
        None => fp.to_owned(),
    }
}

fn resolve_board_stem(board_stem: &str, circuit_name: &str) -> Result<String, CoreError> {
    let trimmed = board_stem.trim();
    if !trimmed.is_empty() {
        crate::path_safety::validate_path_segment(trimmed, "board_stem")?;
        return Ok(trimmed.to_owned());
    }
    Ok(crate::path_safety::sanitize_fallback_stem(circuit_name))
}

fn refdes_prefix(refdes: &str) -> String {
    let prefix: String = refdes.chars().take_while(|c| !c.is_ascii_digit()).collect();
    if prefix.is_empty() {
        "U".to_owned()
    } else {
        prefix
    }
}

fn is_virtual_refdes(refdes: &str) -> bool {
    refdes.starts_with('#')
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        let mut out = String::with_capacity(field.len() + 2);
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        field.to_owned()
    }
}

/// Deterministic RFC 4122-formatted UUID derived from `seed` (e.g., `Component::id`).
fn deterministic_uuid(seed: &str) -> String {
    let hi = fnv1a_64(0xcbf2_9ce4_8422_2325, seed.as_bytes());
    let lo = fnv1a_64(0xaf63_dc4c_8601_ec8c, seed.as_bytes());

    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    // Set version 5 (deterministic) and RFC 4122 variant bits.
    bytes[6] = (bytes[6] & 0x0f) + 0x50;
    bytes[8] = (bytes[8] & 0x3f) + 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

fn fnv1a_64(offset_basis: u64, data: &[u8]) -> u64 {
    let mut hash = offset_basis;
    for &byte in data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Natural alphanumeric comparator so `"R2" < "R10"` and `"2" < "11"`.
pub(crate) fn cmp_natural(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ia = 0;
    let mut ib = 0;

    while ia < ab.len() && ib < bb.len() {
        let a_digit = ab[ia].is_ascii_digit();
        let b_digit = bb[ib].is_ascii_digit();

        if a_digit && b_digit {
            let start_a = ia;
            while ia < ab.len() && ab[ia].is_ascii_digit() {
                ia += 1;
            }
            let start_b = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }

            let num_a = &ab[start_a..ia];
            let num_b = &bb[start_b..ib];
            let trimmed_a = strip_leading_zeros(num_a);
            let trimmed_b = strip_leading_zeros(num_b);

            let ord = trimmed_a
                .len()
                .cmp(&trimmed_b.len())
                .then_with(|| trimmed_a.cmp(trimmed_b))
                .then_with(|| num_a.len().cmp(&num_b.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = ab[ia].cmp(&bb[ib]);
            if ord != Ordering::Equal {
                return ord;
            }
            ia += 1;
            ib += 1;
        }
    }

    ab.len().cmp(&bb.len())
}

fn strip_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_non_zero = digits
        .iter()
        .position(|&b| b != b'0')
        .unwrap_or(digits.len());
    &digits[first_non_zero..]
}

fn atom(s: &str) -> SExpr {
    SExpr::Atom(s.to_owned())
}

fn quoted(s: &str) -> SExpr {
    SExpr::Quoted(s.to_owned())
}

const fn list(items: Vec<SExpr>) -> SExpr {
    SExpr::List(items)
}

fn kv_quoted(key: &str, value: &str) -> SExpr {
    list(vec![atom(key), quoted(value)])
}

fn field_expr(name: &str, value: &str) -> SExpr {
    list(vec![atom("field"), kv_quoted("name", name), quoted(value)])
}

fn property_kv_expr(name: &str, value: &str) -> SExpr {
    list(vec![
        atom("property"),
        kv_quoted("name", name),
        kv_quoted("value", value),
    ])
}

fn property_flag_expr(name: &str) -> SExpr {
    list(vec![atom("property"), kv_quoted("name", name)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Net, Pin, ReviewPin, ReviewTarget, Sourcing, Unit};

    #[test]
    fn export_options_resolve_defaults_to_all_three_formats() {
        assert_eq!(ExportOptions::default().resolve(), (true, true, true));
        assert_eq!(
            ExportOptions {
                net: true,
                sch: false,
                bom: false,
            }
            .resolve(),
            (true, false, false)
        );
        assert_eq!(
            ExportOptions {
                net: false,
                sch: true,
                bom: false,
            }
            .resolve(),
            (false, true, false)
        );
        assert_eq!(
            ExportOptions {
                net: false,
                sch: false,
                bom: true,
            }
            .resolve(),
            (false, false, true)
        );
    }

    #[test]
    fn cmp_natural_orders_numbers_leading_zeros_and_prefixes() {
        let mut refs = vec!["R10", "R2", "R1", "C10", "C2", "R02", "U1"];
        refs.sort_by(|a, b| cmp_natural(a, b));
        assert_eq!(refs, vec!["C2", "C10", "R1", "R2", "R02", "R10", "U1"]);
        assert_eq!(cmp_natural("A", "A1"), Ordering::Less);
        assert_eq!(cmp_natural("00", "0"), Ordering::Greater);
    }

    #[test]
    fn helpers_handle_edge_cases_deterministically() {
        assert_eq!(split_symbol_id("Device:R"), ("Device", "R"));
        assert_eq!(split_symbol_id("BareSym"), ("Netloom", "BareSym"));
        assert_eq!(split_symbol_id(":EmptyLib"), ("Netloom", ":EmptyLib"));
        assert_eq!(split_symbol_id("EmptyPart:"), ("Netloom", "EmptyPart:"));

        assert_eq!(
            strip_footprint_lib_prefix(Some("Resistor_SMD:R_0603_1608Metric")),
            "R_0603_1608Metric"
        );
        assert_eq!(strip_footprint_lib_prefix(Some("0603")), "0603");
        assert_eq!(strip_footprint_lib_prefix(Some("   ")), "");
        assert_eq!(strip_footprint_lib_prefix(None), "");

        assert_eq!(
            resolve_board_stem("my_board", "circuit").unwrap(),
            "my_board"
        );
        assert_eq!(resolve_board_stem("   ", "circuit_a").unwrap(), "circuit_a");
        assert_eq!(resolve_board_stem("", "").unwrap(), "circuit");
        assert!(matches!(
            resolve_board_stem("../escape", "circuit"),
            Err(CoreError::Validation(_))
        ));

        assert_eq!(refdes_prefix("R10"), "R");
        assert_eq!(refdes_prefix("J_PWR"), "J_PWR");
        assert_eq!(refdes_prefix("123"), "U");

        assert_eq!(csv_escape("10k"), "10k");
        assert_eq!(csv_escape("R1, R2"), "\"R1, R2\"");
        assert_eq!(csv_escape("1\" spacer"), "\"1\"\" spacer\"");
        assert_eq!(csv_escape("line1\nline2"), "\"line1\nline2\"");

        let uuid1 = deterministic_uuid("cmp_01");
        let uuid2 = deterministic_uuid("cmp_01");
        let uuid3 = deterministic_uuid("cmp_02");
        assert_eq!(uuid1, uuid2);
        assert_ne!(uuid1, uuid3);
        assert_eq!(uuid1.len(), 36);
        assert_eq!(uuid1.as_bytes()[14], b'5');
        assert!(matches!(uuid1.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn libparts_emits_footprints_only_when_ki_fp_filters_is_non_empty() {
        use crate::symbol::{Point, SymbolProperty};

        let mut circuit = Circuit::new("fp_test");
        circuit.components.push(Component::new(
            "R1",
            "Device:R",
            "10k",
            None,
            AssemblyBucket::BasicSmd,
            Sourcing::default(),
            vec![Unit::new(1, None, None, Vec::new())],
        ));
        circuit.components.push(Component::new(
            "C1",
            "Device:C",
            "100nF",
            None,
            AssemblyBucket::BasicSmd,
            Sourcing::default(),
            vec![Unit::new(1, None, None, Vec::new())],
        ));

        let make_sym = |id: &str, fp_filter: &str| {
            let mut props = BTreeMap::new();
            props.insert(
                "ki_fp_filters".to_owned(),
                SymbolProperty {
                    name: "ki_fp_filters".to_owned(),
                    value: fp_filter.to_owned(),
                    at: Point { x: 0.0, y: 0.0 },
                    angle: 0.0,
                    hide: true,
                },
            );
            SymbolDefinition {
                symbol_id: id.to_owned(),
                power_scope: None,
                in_bom: true,
                on_board: true,
                pin_names_offset: None,
                pin_names_hide: false,
                pin_numbers_hide: false,
                properties: props,
                shared_graphics: Vec::new(),
                shared_pins: Vec::new(),
                units: BTreeMap::new(),
            }
        };

        let mut symbols = SymbolLibrary::new();
        symbols.insert(make_sym("Device:R", "R_* R_SMD_*"));
        symbols.insert(make_sym("Device:C", "   "));

        let (netlist, _) = render_kicad_netlist(&circuit, &symbols, "fp_test.circuit.yaml");
        assert!(netlist.contains("(fp \"R_*\")"));
        assert!(netlist.contains("(fp \"R_SMD_*\")"));
        assert_eq!(netlist.matches("(footprints").count(), 1);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn netlist_and_bom_exporters_handle_buckets_virtual_symbols_and_review_pins() {
        let mut circuit = Circuit::new("mini_board");
        circuit.nets.push(Net::power_rail(
            "+12V",
            Some("Power"),
            crate::model::PowerRailDrive::External,
        ));
        circuit.nets.push(Net::new("SIG", None));

        let mut p1 = Pin::new("1", "IN", PinElectricalType::Input);
        p1.state = PinState::Connected { net: "+12V".into() };
        let mut p2 = Pin::new("2", "", PinElectricalType::Passive);
        p2.state = PinState::Connected { net: "SIG".into() };
        let mut p3 = Pin::new("3", "NC", PinElectricalType::NoConnect);
        p3.state = PinState::NoConnect;

        circuit.components.push(Component::new(
            "R10",
            "Device:R",
            "10k",
            Some("Resistor_SMD:R_0603_1608Metric"),
            AssemblyBucket::BasicSmd,
            Sourcing {
                lcsc: Some("C25804".into()),
                datasheet_path: Some("datasheets/C25804.pdf".into()),
                ..Sourcing::default()
            },
            vec![Unit::new(1, None, None, vec![p1.clone(), p2.clone()])],
        ));
        circuit.components.push(Component::new(
            "R2",
            "Device:R",
            "10k",
            Some("Resistor_SMD:R_0603_1608Metric"),
            AssemblyBucket::BasicSmd,
            Sourcing {
                lcsc: Some("C25804".into()),
                ..Sourcing::default()
            },
            vec![Unit::new(1, None, None, vec![p2.clone(), p3])],
        ));
        circuit.components.push(Component::new(
            "U1",
            "Custom:Amp",
            "OPAMP",
            Some("Package_SO:SOIC-8"),
            AssemblyBucket::ExtendedSmd,
            Sourcing {
                lcsc: Some("C12345".into()),
                mpn: Some("OPAMP-1".into()),
                manufacturer: Some("TI".into()),
                vendor: Some("LCSC".into()),
                vendor_sku: Some("C12345".into()),
                product_url: Some("https://lcsc.com/C12345".into()),
                datasheet_url: Some("https://lcsc.com/C12345.pdf".into()),
                notes: Some("Primary amp".into()),
                ..Sourcing::default()
            },
            vec![Unit::new(1, None, None, vec![p1])],
        ));
        // SMD without LCSC -> excluded from BOM, included in .net
        circuit.components.push(Component::new(
            "R99",
            "Device:R",
            "1k",
            Some("Resistor_SMD:R_0603_1608Metric"),
            AssemblyBucket::BasicSmd,
            Sourcing::default(),
            vec![Unit::new(1, None, None, Vec::new())],
        ));
        // Manual THT -> excluded from BOM, included in .net without dnp
        circuit.components.push(Component::new(
            "J1",
            "Connector:Jack",
            "JACK",
            Some("Connector:Jack_THT"),
            AssemblyBucket::ManualTht,
            Sourcing {
                vendor: Some("Thonk".into()),
                ..Sourcing::default()
            },
            vec![Unit::new(1, None, None, Vec::new())],
        ));
        // DNP with LCSC -> excluded from BOM, marked dnp + exclude_from_bom in .net
        circuit.components.push(Component::new(
            "TP1",
            "Connector:TestPoint",
            "TP_SIG",
            Some("TestPoint:TP_1.0mm"),
            AssemblyBucket::Dnp,
            Sourcing {
                lcsc: Some("C5199801".into()),
                ..Sourcing::default()
            },
            vec![Unit::new(1, None, None, vec![p2])],
        ));
        // Virtual power symbol -> excluded from BOTH .net and BOM
        circuit.components.push(Component::new(
            "#PWR01",
            "power:+12V",
            "+12V",
            None,
            AssemblyBucket::Dnp,
            Sourcing::default(),
            vec![Unit::new(1, None, None, Vec::new())],
        ));
        // Review Pin -> excluded from BOTH .net and BOM
        circuit.review_pins.push(ReviewPin::new(
            ReviewTarget::Circuit,
            "human",
            "SECRET_REVIEW_PIN_NOTE",
            Some("agy"),
        ));

        let symbols = SymbolLibrary::new();
        let (netlist, net_stats) =
            render_kicad_netlist(&circuit, &symbols, "mini_board.circuit.yaml");
        assert_eq!(net_stats.component_count, 6);
        assert_eq!(net_stats.net_count, 2);
        assert!(netlist.contains("(version \"E\")"));
        assert!(netlist.contains("(name \"dnp\")"));
        assert!(netlist.contains("(name \"exclude_from_bom\")"));
        assert!(netlist.contains("(class \"Power\")"));
        assert!(netlist.contains("(class \"Default\")"));
        assert!(netlist.contains("(pinfunction \"IN\")"));
        assert!(!netlist.contains("#PWR01"));
        assert!(!netlist.contains("SECRET_REVIEW_PIN_NOTE"));
        // Verify valid S-expression round-trip
        assert!(SExpr::parse(&netlist).is_ok());

        let (bom, bom_stats) = render_jlcpcb_bom_csv(&circuit);
        assert_eq!(bom_stats.row_count, 2);
        assert_eq!(bom_stats.placement_count, 3);
        let lines: Vec<&str> = bom.lines().collect();
        assert_eq!(lines[0], JLCPCB_BOM_HEADER);
        assert_eq!(lines[1], "10k,\"R2, R10\",R_0603_1608Metric,C25804");
        assert_eq!(lines[2], "OPAMP,U1,SOIC-8,C12345");
        assert!(!bom.contains("J1"));
        assert!(!bom.contains("TP1"));
        assert!(!bom.contains("R99"));
        assert!(!bom.contains("#PWR01"));
        assert!(!bom.contains("SECRET_REVIEW_PIN_NOTE"));

        // Verify export_to_dir writes all three artifacts (.net, .kicad_sch, BOM CSV) by default
        let dir = tempfile::tempdir().unwrap();
        let result = export_to_dir(
            &circuit,
            &symbols,
            None,
            "mini_board",
            dir.path(),
            ExportOptions::default(),
        )
        .unwrap();
        assert_eq!(result.artifacts.len(), 3);
        assert_eq!(result.netlist_components, Some(6));
        assert_eq!(result.netlist_nets, Some(2));
        assert_eq!(result.schematic_units, Some(6));
        assert_eq!(result.schematic_pwr_flags, Some(1));
        assert_eq!(result.schematic_no_connects, Some(1));
        assert_eq!(result.bom_rows, Some(2));
        assert_eq!(result.bom_placements, Some(3));
        assert!(dir.path().join("mini_board.net").exists());
        assert!(dir.path().join("mini_board.kicad_sch").exists());
        assert!(dir.path().join("mini_board_jlcpcb_bom.csv").exists());

        let sch_text = std::fs::read_to_string(dir.path().join("mini_board.kicad_sch")).unwrap();
        assert!(SExpr::parse(&sch_text).is_ok());
        assert!(sch_text.contains("power:PWR_FLAG"));
        assert!(sch_text.contains("#FLG01"));
        assert!(sch_text.contains("(no_connect"));
        assert!(sch_text.contains("(dnp yes)"));
        assert!(sch_text.contains("(in_bom no)"));
        assert!(!sch_text.contains("SECRET_REVIEW_PIN_NOTE"));
        assert!(!sch_text.contains("#PWR01"));
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;
        use crate::proptest_support::{adversarial_path_string, arb_utf8_string, proptest_config};

        proptest! {
            #![proptest_config(proptest_config())]

            #[test]
            fn resolve_board_stem_arbitrary_never_panics_and_is_safe(
                board_stem in arb_utf8_string(),
                circuit_name in arb_utf8_string(),
            ) {
                if let Ok(stem) = resolve_board_stem(&board_stem, &circuit_name) {
                    prop_assert!(
                        crate::path_safety::validate_path_segment(&stem, "board_stem").is_ok()
                    );
                }
            }

            #[test]
            fn resolve_board_stem_adversarial_never_panics_and_is_safe(
                board_stem in adversarial_path_string(),
                circuit_name in adversarial_path_string(),
            ) {
                if let Ok(stem) = resolve_board_stem(&board_stem, &circuit_name) {
                    prop_assert!(
                        crate::path_safety::validate_path_segment(&stem, "board_stem").is_ok()
                    );
                }
            }
        }
    }
}
