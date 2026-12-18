//! Deterministic, self-contained KiCad 10 `.kicad_sch` schematic exporter.
//!
//! - Embeds flattened `lib_symbols` directly from `<board>.symbols.kicad_sym` (zero external
//!   KiCad library lookup required).
//! - Places Units using `<board>.layout.yaml` coordinates/rotations/mirrors when present,
//!   falling back to a deterministic block-grouped grid auto-layout when absent or incomplete.
//! - Emits isolated `power:PWR_FLAG` symbols on externally driven Power Rails (only inside
//!   `.kicad_sch`, never in `.net` or BOM exports).
//! - Places explicit `no_connect` markers on `PinState::NoConnect` pins.
//! - Sets `(dnp yes|no)` and `(in_bom yes|no)` attributes from each Component's `AssemblyBucket`.
//! - Strictly excludes non-electrical Review Pins.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::model::{
    AssemblyBucket, Circuit, Component, Pin, PinElectricalType, PinState, SheetLayout, Unit,
    UnitPlacement,
};
use crate::symbol::sexpr::{SExpr, fmt_f64};
use crate::symbol::{
    FillType, PinGraphicStyle, Point, Stroke, SymbolDefinition, SymbolGraphic, SymbolLibrary,
    SymbolPin, SymbolProperty, SymbolUnit,
};

use super::{
    atom, cmp_natural, collect_component_custom_fields, deterministic_uuid, is_virtual_refdes,
    kv_quoted, list, quoted, resolve_component_datasheet, split_symbol_id,
};

/// Native KiCad 10 schematic file format version.
pub const KICAD_SCH_VERSION: u32 = 2025_1024;

/// KiCad schematic snap grid in millimeters (50 mil = 1.27 mm).
const SCHEMATIC_GRID_MM: f64 = 1.27;
/// Wire stub length extending outward from a connected pin (200 mil = 5.08 mm).
const PIN_STUB_MM: f64 = 5.08;
/// Default left/top sheet margin for deterministic auto-layout (mm, on 2.54 mm grid).
const AUTO_ORIGIN_X_MM: f64 = 30.48;
const AUTO_ORIGIN_Y_MM: f64 = 30.48;
/// Horizontal pitch between Units in a Block during auto-layout (mm).
const AUTO_COL_PITCH_MM: f64 = 45.72; // 36 * 1.27 mm
/// Vertical pitch between Units in a Block during auto-layout (mm).
const AUTO_ROW_PITCH_MM: f64 = 35.56; // 28 * 1.27 mm
/// Gap between adjacent Block clusters during auto-layout (mm).
const BLOCK_GAP_MM: f64 = 25.40; // 20 * 1.27 mm
/// Maximum columns inside one Block cluster during auto-layout.
const MAX_COLS_PER_BLOCK: usize = 4;
/// Maximum Block clusters per horizontal row during auto-layout.
const MAX_BLOCKS_PER_ROW: usize = 3;
/// Vertical offset below all placed Units for the isolated `PWR_FLAG` row (mm).
const PWR_FLAG_ROW_OFFSET_MM: f64 = 25.40;
/// Horizontal spacing between isolated `PWR_FLAG` symbols (mm).
const PWR_FLAG_PITCH_MM: f64 = 25.40;

const STANDARD_SYMBOL_PROPS: &[&str] = &[
    "Reference",
    "Value",
    "Footprint",
    "Datasheet",
    "Description",
];

/// Summary counts returned alongside a rendered KiCad 10 `.kicad_sch` schematic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchematicStats {
    /// Total physical Component Units placed on the sheet.
    pub unit_count: usize,
    /// Total isolated `power:PWR_FLAG` symbols emitted for externally driven Power Rails.
    pub pwr_flag_count: usize,
    /// Total explicit `no_connect` markers emitted for No-Connect pins.
    pub no_connect_count: usize,
    /// Number of Units placed from `<board>.layout.yaml`.
    pub layout_placed_units: usize,
    /// Number of Units placed via deterministic grid/block auto-layout fallback.
    pub auto_placed_units: usize,
}

/// Renders a deterministic, self-contained KiCad 10 `.kicad_sch` schematic from `circuit`,
/// embedded flattened `symbols`, and optional `layout`.
#[allow(clippy::too_many_lines)]
pub fn render_kicad_schematic(
    circuit: &Circuit,
    symbols: &SymbolLibrary,
    layout: Option<&SheetLayout>,
    board_stem: &str,
) -> (String, SchematicStats) {
    let mut physical_components: Vec<&Component> = circuit
        .components
        .iter()
        .filter(|comp| !is_virtual_refdes(&comp.refdes))
        .collect();
    physical_components
        .sort_by(|a, b| cmp_natural(&a.refdes, &b.refdes).then_with(|| a.id.cmp(&b.id)));

    let root_uuid = deterministic_uuid(&format!("kicad_sch:root:{board_stem}"));

    // Resolve placements (honoring SheetLayout when present, falling back deterministically).
    let (placements, layout_placed_units, auto_placed_units) =
        resolve_unit_placements(circuit, &physical_components, layout);

    // Resolve or synthesize flattened SymbolDefinitions for all referenced symbol_ids.
    let resolved_symbols = collect_resolved_symbols(&physical_components, symbols);

    // Determine externally driven Power Rails that have at least one connected physical pin.
    let connected_nets: BTreeSet<&str> = collect_connected_nets(&physical_components);
    let mut pwr_flag_rails: Vec<&str> = circuit
        .nets
        .iter()
        .filter(|net| {
            net.power_rail
                .as_ref()
                .is_some_and(|rail| rail.externally_driven)
                && connected_nets.contains(net.name.as_str())
        })
        .map(|net| net.name.as_str())
        .collect();
    pwr_flag_rails.sort_by(|a, b| cmp_natural(a, b));
    pwr_flag_rails.dedup();

    // Build `(lib_symbols ...)` section.
    let mut lib_sym_items = vec![atom("lib_symbols")];
    for (lib_id, def) in &resolved_symbols {
        lib_sym_items.push(symbol_def_to_lib_symbol_sexpr(def, lib_id));
    }
    if !pwr_flag_rails.is_empty() {
        lib_sym_items.push(builtin_pwr_flag_lib_symbol_sexpr());
    }

    // Pre-compute all physical pin sheet coordinates so wire stubs never short an adjacent pin.
    let mut all_pin_keys: HashSet<(i64, i64)> = HashSet::new();
    let mut placed_unit_records: Vec<PlacedUnitRecord<'_>> = Vec::new();
    let mut max_y = AUTO_ORIGIN_Y_MM;

    for comp in &physical_components {
        let lib_id = canonical_lib_id(&comp.symbol_id);
        let sym_def = &resolved_symbols[&lib_id];

        let mut units: Vec<&Unit> = comp.units.iter().collect();
        units.sort_by_key(|u| u.unit_number);

        for unit in units {
            let placement = placements[unit.id.as_str()];
            let (sx, sy, angle, kicad_mirror) = placement_to_kicad(placement);
            max_y = max_y.max(sy);

            let pin_geoms = resolve_unit_pin_geometries(unit, sym_def, sx, sy, angle, kicad_mirror);
            for pg in &pin_geoms {
                all_pin_keys.insert(pt_key(pg.wx, pg.wy));
                max_y = max_y.max(pg.wy);
            }

            placed_unit_records.push(PlacedUnitRecord {
                comp,
                unit,
                lib_id: lib_id.clone(),
                sym_def,
                sx,
                sy,
                angle,
                kicad_mirror,
                pins: pin_geoms,
            });
        }
    }

    // Build connectivity primitives (wires, net labels, no_connect markers) and placed symbols.
    let mut wire_nodes: Vec<SExpr> = Vec::new();
    let mut label_nodes: Vec<SExpr> = Vec::new();
    let mut no_connect_nodes: Vec<SExpr> = Vec::new();
    let mut no_connect_keys: HashSet<(i64, i64)> = HashSet::new();
    let mut symbol_nodes: Vec<SExpr> = Vec::new();
    let mut occupied_stub_points: HashSet<(i64, i64)> = all_pin_keys.clone();

    for rec in &placed_unit_records {
        symbol_nodes.push(build_placed_symbol_sexpr(rec, &root_uuid));

        for pg in &rec.pins {
            match &pg.state {
                PinState::NoConnect => {
                    let key = pt_key(pg.wx, pg.wy);
                    if no_connect_keys.insert(key) {
                        no_connect_nodes.push(list(vec![
                            atom("no_connect"),
                            at_xy(pg.wx, pg.wy),
                            kv_quoted(
                                "uuid",
                                &deterministic_uuid(&format!(
                                    "nc:{}:{}:{}",
                                    rec.comp.id, rec.unit.unit_number, pg.number
                                )),
                            ),
                        ]));
                    }
                }
                PinState::Connected { net } => {
                    let (lx, ly, justify) = emit_pin_net_stub(
                        pg,
                        &mut occupied_stub_points,
                        &mut wire_nodes,
                        &format!("{}:{}:{}", rec.comp.id, rec.unit.unit_number, pg.number),
                    );
                    label_nodes.push(build_global_label_sexpr(
                        net,
                        lx,
                        ly,
                        justify,
                        &deterministic_uuid(&format!(
                            "lbl:{}:{}:{}:{net}",
                            rec.comp.id, rec.unit.unit_number, pg.number
                        )),
                    ));
                }
                PinState::Floating => {}
            }
        }
    }

    // Emit isolated `power:PWR_FLAG` symbols for externally driven Power Rails.
    let pwr_flag_y = snap_to_grid(max_y + PWR_FLAG_ROW_OFFSET_MM, SCHEMATIC_GRID_MM);
    for (idx, rail_name) in pwr_flag_rails.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let fx = snap_to_grid(
            AUTO_ORIGIN_X_MM + (idx as f64) * PWR_FLAG_PITCH_MM,
            SCHEMATIC_GRID_MM,
        );
        let fy = pwr_flag_y;
        let flg_ref = format!("#FLG{:02}", idx + 1);
        symbol_nodes.push(build_pwr_flag_symbol_sexpr(&flg_ref, fx, fy, &root_uuid));

        let lx = snap_to_grid(fx + PIN_STUB_MM, SCHEMATIC_GRID_MM);
        wire_nodes.push(build_wire_sexpr(
            fx,
            fy,
            lx,
            fy,
            &deterministic_uuid(&format!("pwr_flag_wire:{flg_ref}:{rail_name}")),
        ));
        label_nodes.push(build_global_label_sexpr(
            rail_name,
            lx,
            fy,
            LabelSide::Right,
            &deterministic_uuid(&format!("pwr_flag_lbl:{flg_ref}:{rail_name}")),
        ));
    }

    // Assemble top-level `(kicad_sch ...)` document.
    let mut root_items = vec![
        atom("kicad_sch"),
        list(vec![atom("version"), atom(&KICAD_SCH_VERSION.to_string())]),
        kv_quoted("generator", "eeschema"),
        kv_quoted("generator_version", "10.0"),
        kv_quoted("uuid", &root_uuid),
        kv_quoted("paper", "A3"),
        list(vec![
            atom("title_block"),
            kv_quoted("title", &circuit.name),
            kv_quoted("date", ""),
            kv_quoted("rev", ""),
            kv_quoted("company", ""),
        ]),
        list(lib_sym_items),
    ];

    root_items.extend(no_connect_nodes);
    root_items.extend(wire_nodes);
    root_items.extend(label_nodes);
    root_items.extend(symbol_nodes);
    root_items.push(list(vec![
        atom("sheet_instances"),
        list(vec![atom("path"), quoted("/"), kv_quoted("page", "1")]),
    ]));
    root_items.push(list(vec![atom("embedded_fonts"), atom("no")]));

    let stats = SchematicStats {
        unit_count: placed_unit_records.len(),
        pwr_flag_count: pwr_flag_rails.len(),
        no_connect_count: no_connect_keys.len(),
        layout_placed_units,
        auto_placed_units,
    };

    (list(root_items).to_kicad_string(), stats)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KicadMirror {
    /// KiCad `(mirror x)` — mirrors across X axis (flips Y: top <-> bottom).
    X,
    /// KiCad `(mirror y)` — mirrors across Y axis (flips X: left <-> right).
    Y,
}

impl KicadMirror {
    const fn as_str(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Y => "y",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelSide {
    Left,
    Right,
}

struct PlacedPinGeom {
    number: String,
    wx: f64,
    wy: f64,
    out_dx: f64,
    out_dy: f64,
    state: PinState,
}

struct PlacedUnitRecord<'a> {
    comp: &'a Component,
    unit: &'a Unit,
    lib_id: String,
    sym_def: &'a SymbolDefinition,
    sx: f64,
    sy: f64,
    angle: i32,
    kicad_mirror: Option<KicadMirror>,
    pins: Vec<PlacedPinGeom>,
}

/// Converts a Netloom `UnitPlacement` into KiCad `.kicad_sch` `(x, y, angle, mirror)`.
///
/// Netloom's `mirror_x` is a horizontal flip (negates local X -> KiCad `(mirror y)`),
/// and `mirror_y` is a vertical flip (negates local Y -> KiCad `(mirror x)`).
/// When both `mirror_x` and `mirror_y` are set, they combine into a 180° rotation.
fn placement_to_kicad(placement: UnitPlacement) -> (f64, f64, i32, Option<KicadMirror>) {
    let sx = snap_to_grid(placement.x, SCHEMATIC_GRID_MM);
    let sy = snap_to_grid(placement.y, SCHEMATIC_GRID_MM);
    let rot = normalize_angle_90(placement.rotation_deg);

    let (kicad_rot, mirror) = match (placement.mirror_x, placement.mirror_y) {
        (false, false) => (rot, None),
        // KiCad applies rotation BEFORE mirror: R(rot) * M == M * R(-rot).
        (true, false) => ((360 - rot) % 360, Some(KicadMirror::Y)),
        (false, true) => ((360 - rot) % 360, Some(KicadMirror::X)),
        (true, true) => ((rot + 180) % 360, None),
    };

    (sx, sy, kicad_rot, mirror)
}

/// Normalizes an integer degree rotation to the nearest KiCad 90° increment in `{0, 90, 180, 270}`.
const fn normalize_angle_90(deg: i32) -> i32 {
    let norm = deg.rem_euclid(360);
    (((norm + 45) / 90) % 4) * 90
}

/// Snaps `value` to the nearest multiple of `grid_mm`, normalizing `-0.0` to `0.0`.
fn snap_to_grid(value: f64, grid_mm: f64) -> f64 {
    let snapped = (value / grid_mm).round() * grid_mm;
    if snapped == 0.0 { 0.0 } else { snapped }
}

/// Quantizes a millimeter coordinate to integer micrometers for exact point-collision keys.
#[allow(clippy::cast_possible_truncation)]
fn pt_key(x: f64, y: f64) -> (i64, i64) {
    ((x * 1000.0).round() as i64, (y * 1000.0).round() as i64)
}

/// Transforms a KiCad symbol local point (Y-up) into schematic sheet coordinates (Y-down).
///
/// Matches KiCad 10 `SCH_SYMBOL` transform order: rotates CCW by `angle` in Y-up space first,
/// then applies optional mirror (`(mirror x)` negates Y, `(mirror y)` negates X), then converts
/// Y-up to Y-down and translates by `(sx, sy)`.
fn pin_world(
    sx: f64,
    sy: f64,
    angle: i32,
    mirror: Option<KicadMirror>,
    px: f64,
    py: f64,
) -> (f64, f64) {
    let (rx, ry) = match angle {
        90 => (-py, px),
        180 => (-px, -py),
        270 => (py, -px),
        _ => (px, py),
    };
    let (mx, my) = match mirror {
        None => (rx, ry),
        Some(KicadMirror::X) => (rx, -ry),
        Some(KicadMirror::Y) => (-rx, ry),
    };
    (normalize_zero(sx + mx), normalize_zero(sy - my))
}

/// Transforms a local Y-up direction vector `(dx, dy)` into a sheet Y-down direction vector.
fn vector_world(angle: i32, mirror: Option<KicadMirror>, dx: f64, dy: f64) -> (f64, f64) {
    let (rx, ry) = match angle {
        90 => (-dy, dx),
        180 => (-dx, -dy),
        270 => (dy, -dx),
        _ => (dx, dy),
    };
    let (mx, my) = match mirror {
        None => (rx, ry),
        Some(KicadMirror::X) => (rx, -ry),
        Some(KicadMirror::Y) => (-rx, ry),
    };
    (normalize_zero(mx), normalize_zero(-my))
}

fn normalize_zero(v: f64) -> f64 {
    if v.abs() < 1e-9 { 0.0 } else { v }
}

/// Computes the outward unit vector (in local Y-up space) pointing AWAY from the symbol body.
///
/// In KiCad `.kicad_sym`, `pin.angle` points *into* the symbol body (`0` = right, `90` = up,
/// `180` = left, `270` = down), so the outward direction is `pin.angle + 180°`.
fn outward_local_dir(pin_angle_deg: f64) -> (f64, f64) {
    #[allow(clippy::cast_possible_truncation)]
    let rounded = normalize_angle_90(pin_angle_deg.round() as i32);
    match rounded {
        90 => (0.0, -1.0),
        180 => (1.0, 0.0),
        270 => (0.0, 1.0),
        _ => (-1.0, 0.0),
    }
}

fn resolve_unit_placements(
    circuit: &Circuit,
    components: &[&Component],
    layout: Option<&SheetLayout>,
) -> (BTreeMap<String, UnitPlacement>, usize, usize) {
    let mut placements: BTreeMap<String, UnitPlacement> = BTreeMap::new();
    let mut layout_placed = 0usize;
    let mut max_existing_y = 0.0_f64;

    if let Some(sheet_layout) = layout {
        for comp in components {
            for unit in &comp.units {
                if let Some(&pl) = sheet_layout.units.get(&unit.id) {
                    max_existing_y = max_existing_y.max(pl.y);
                    placements.insert(unit.id.clone(), pl);
                    layout_placed += 1;
                }
            }
        }
    }

    // Collect ordered block names from the Circuit, plus any unknown block names and unassigned.
    let mut block_order: Vec<Option<String>> = circuit
        .blocks
        .iter()
        .map(|b| Some(b.name.clone()))
        .collect();
    let known_blocks: HashSet<&str> = circuit.blocks.iter().map(|b| b.name.as_str()).collect();

    let mut grouped: BTreeMap<Option<String>, Vec<&Unit>> = BTreeMap::new();
    for comp in components {
        let mut units: Vec<&Unit> = comp.units.iter().collect();
        units.sort_by_key(|u| u.unit_number);
        for unit in units {
            if let Some(ref b) = unit.block
                && !known_blocks.contains(b.as_str())
                && !block_order.contains(&Some(b.clone()))
            {
                block_order.push(Some(b.clone()));
            }
            grouped.entry(unit.block.clone()).or_default().push(unit);
        }
    }
    if grouped.contains_key(&None) {
        block_order.push(None);
    }

    // Place any remaining unplaced Units in deterministic block-grouped grids.
    let start_y = if layout_placed > 0 {
        snap_to_grid(max_existing_y + AUTO_ROW_PITCH_MM, SCHEMATIC_GRID_MM)
    } else {
        AUTO_ORIGIN_Y_MM
    };

    let mut cursor_x = AUTO_ORIGIN_X_MM;
    let mut cursor_y = start_y;
    let mut row_max_height = 0.0_f64;
    let mut blocks_in_row = 0usize;
    let mut auto_placed = 0usize;

    for block_key in block_order {
        let Some(block_units) = grouped.get(&block_key) else {
            continue;
        };
        let unplaced: Vec<&Unit> = block_units
            .iter()
            .copied()
            .filter(|u| !placements.contains_key(&u.id))
            .collect();
        if unplaced.is_empty() {
            continue;
        }

        let cols = unplaced.len().clamp(1, MAX_COLS_PER_BLOCK);
        let rows = unplaced.len().div_ceil(cols);
        #[allow(clippy::cast_precision_loss)]
        let block_width = (cols as f64) * AUTO_COL_PITCH_MM;
        #[allow(clippy::cast_precision_loss)]
        let block_height = (rows as f64) * AUTO_ROW_PITCH_MM;

        if blocks_in_row >= MAX_BLOCKS_PER_ROW {
            cursor_x = AUTO_ORIGIN_X_MM;
            cursor_y += row_max_height + BLOCK_GAP_MM;
            row_max_height = 0.0;
            blocks_in_row = 0;
        }

        for (idx, unit) in unplaced.iter().enumerate() {
            let col = idx % cols;
            let row = idx / cols;
            #[allow(clippy::cast_precision_loss)]
            let raw_x = cursor_x + (col as f64) * AUTO_COL_PITCH_MM;
            #[allow(clippy::cast_precision_loss)]
            let raw_y = cursor_y + (row as f64) * AUTO_ROW_PITCH_MM;

            placements.insert(
                unit.id.clone(),
                UnitPlacement {
                    x: snap_to_grid(raw_x, SCHEMATIC_GRID_MM),
                    y: snap_to_grid(raw_y, SCHEMATIC_GRID_MM),
                    rotation_deg: 0,
                    mirror_x: false,
                    mirror_y: false,
                },
            );
            auto_placed += 1;
        }

        cursor_x += block_width + BLOCK_GAP_MM;
        row_max_height = row_max_height.max(block_height);
        blocks_in_row += 1;
    }

    (placements, layout_placed, auto_placed)
}

fn canonical_lib_id(symbol_id: &str) -> String {
    let (lib, part) = split_symbol_id(symbol_id);
    format!("{lib}:{part}")
}

fn collect_resolved_symbols(
    components: &[&Component],
    symbols: &SymbolLibrary,
) -> BTreeMap<String, SymbolDefinition> {
    let mut map: BTreeMap<String, SymbolDefinition> = BTreeMap::new();
    for comp in components {
        let lib_id = canonical_lib_id(&comp.symbol_id);
        if map.contains_key(&lib_id) {
            continue;
        }
        let def = symbols
            .get(&comp.symbol_id)
            .or_else(|| symbols.get(&lib_id))
            .cloned()
            .unwrap_or_else(|| synthesize_fallback_symbol(&lib_id, comp));
        map.insert(lib_id, def);
    }
    map
}

/// Synthesizes a clean deterministic box `SymbolDefinition` from a Component's own Units/Pins
/// when `<board>.symbols.kicad_sym` does not contain `lib_id` (e.g., synthetic unit tests).
fn synthesize_fallback_symbol(lib_id: &str, comp: &Component) -> SymbolDefinition {
    let (_, part_name) = split_symbol_id(lib_id);
    let mut units = BTreeMap::new();

    for unit in &comp.units {
        let pin_count = unit.pins.len();
        #[allow(clippy::cast_precision_loss)]
        let half_h = ((pin_count.max(2) as f64) * 1.27).max(2.54);
        let half_w = 5.08;

        let mut sym_pins = Vec::with_capacity(pin_count);
        for (idx, pin) in unit.pins.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let y = snap_to_grid(half_h - 1.27 - (idx as f64) * 2.54, SCHEMATIC_GRID_MM);
            sym_pins.push(SymbolPin {
                number: pin.number.clone(),
                name: pin.name.clone(),
                electrical_type: pin.electrical_type,
                graphic_style: PinGraphicStyle::default(),
                at: Point {
                    x: -half_w - 2.54,
                    y,
                },
                angle: 0.0,
                length: 2.54,
                hide: false,
            });
        }

        let graphics = vec![SymbolGraphic::Rectangle {
            start: Point {
                x: -half_w,
                y: half_h,
            },
            end: Point {
                x: half_w,
                y: -half_h,
            },
            stroke: Stroke::default(),
            fill: FillType::Background,
        }];

        units.insert(
            unit.unit_number,
            SymbolUnit {
                unit_number: unit.unit_number,
                body_style: 1,
                graphics,
                pins: sym_pins,
            },
        );
    }

    let mut properties = BTreeMap::new();
    properties.insert(
        "Reference".to_owned(),
        SymbolProperty {
            name: "Reference".to_owned(),
            value: "U".to_owned(),
            at: Point { x: 0.0, y: 5.08 },
            angle: 0.0,
            hide: false,
        },
    );
    properties.insert(
        "Value".to_owned(),
        SymbolProperty {
            name: "Value".to_owned(),
            value: part_name.to_owned(),
            at: Point { x: 0.0, y: -5.08 },
            angle: 0.0,
            hide: false,
        },
    );

    SymbolDefinition {
        symbol_id: lib_id.to_owned(),
        is_power: false,
        in_bom: true,
        on_board: true,
        pin_names_offset: Some(1.016),
        pin_names_hide: false,
        pin_numbers_hide: false,
        properties,
        shared_graphics: Vec::new(),
        units,
    }
}

fn collect_connected_nets<'a>(components: &'a [&Component]) -> BTreeSet<&'a str> {
    let mut nets = BTreeSet::new();
    for comp in components {
        for unit in &comp.units {
            for pin in &unit.pins {
                if let PinState::Connected { net } = &pin.state {
                    nets.insert(net.as_str());
                }
            }
        }
    }
    nets
}

fn resolve_unit_pin_geometries(
    unit: &Unit,
    sym_def: &SymbolDefinition,
    sx: f64,
    sy: f64,
    angle: i32,
    mirror: Option<KicadMirror>,
) -> Vec<PlacedPinGeom> {
    let pin_state_by_num: BTreeMap<&str, &Pin> =
        unit.pins.iter().map(|p| (p.number.as_str(), p)).collect();

    let Some(sym_unit) = sym_def.units.get(&unit.unit_number) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(sym_unit.pins.len());
    for sp in &sym_unit.pins {
        let (wx, wy) = pin_world(sx, sy, angle, mirror, sp.at.x, sp.at.y);
        let (lx, ly) = outward_local_dir(sp.angle);
        let (step_x, step_y) = vector_world(angle, mirror, lx, ly);
        let state = pin_state_by_num
            .get(sp.number.as_str())
            .map_or(PinState::Floating, |p| p.state.clone());
        out.push(PlacedPinGeom {
            number: sp.number.clone(),
            wx,
            wy,
            out_dx: step_x,
            out_dy: step_y,
            state,
        });
    }
    out.sort_by(|a, b| cmp_natural(&a.number, &b.number));
    out
}

/// Emits a short outward wire stub from a connected pin if clear of other pins/stubs,
/// returning the label anchor coordinates and side.
fn emit_pin_net_stub(
    pg: &PlacedPinGeom,
    occupied_points: &mut HashSet<(i64, i64)>,
    wire_nodes: &mut Vec<SExpr>,
    seed: &str,
) -> (f64, f64, LabelSide) {
    let candidate_x = snap_to_grid(pg.wx + pg.out_dx * PIN_STUB_MM, SCHEMATIC_GRID_MM);
    let candidate_y = snap_to_grid(pg.wy + pg.out_dy * PIN_STUB_MM, SCHEMATIC_GRID_MM);
    let mid_x = snap_to_grid(pg.wx + pg.out_dx * (PIN_STUB_MM * 0.5), SCHEMATIC_GRID_MM);
    let mid_y = snap_to_grid(pg.wy + pg.out_dy * (PIN_STUB_MM * 0.5), SCHEMATIC_GRID_MM);

    let side = if pg.out_dx < -0.5 {
        LabelSide::Left
    } else {
        LabelSide::Right
    };

    let end_key = pt_key(candidate_x, candidate_y);
    let mid_key = pt_key(mid_x, mid_y);

    if end_key != pt_key(pg.wx, pg.wy)
        && !occupied_points.contains(&end_key)
        && !occupied_points.contains(&mid_key)
    {
        occupied_points.insert(end_key);
        occupied_points.insert(mid_key);
        wire_nodes.push(build_wire_sexpr(
            pg.wx,
            pg.wy,
            candidate_x,
            candidate_y,
            &deterministic_uuid(&format!("wire:{seed}")),
        ));
        (candidate_x, candidate_y, side)
    } else {
        // Tight custom layout: anchor label directly on the pin endpoint to guarantee zero shorts.
        (pg.wx, pg.wy, side)
    }
}

fn build_wire_sexpr(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> SExpr {
    list(vec![
        atom("wire"),
        list(vec![
            atom("pts"),
            list(vec![atom("xy"), atom(&fmt_f64(x1)), atom(&fmt_f64(y1))]),
            list(vec![atom("xy"), atom(&fmt_f64(x2)), atom(&fmt_f64(y2))]),
        ]),
        list(vec![
            atom("stroke"),
            list(vec![atom("width"), atom("0")]),
            list(vec![atom("type"), atom("default")]),
        ]),
        kv_quoted("uuid", uuid),
    ])
}

fn build_global_label_sexpr(name: &str, x: f64, y: f64, side: LabelSide, uuid: &str) -> SExpr {
    let (angle, justify) = match side {
        LabelSide::Left => (180, "right"),
        LabelSide::Right => (0, "left"),
    };
    list(vec![
        atom("global_label"),
        quoted(name),
        list(vec![atom("shape"), atom("passive")]),
        at_xy_angle(x, y, angle),
        list(vec![atom("fields_autoplaced"), atom("yes")]),
        list(vec![
            atom("effects"),
            list(vec![
                atom("font"),
                list(vec![atom("size"), atom("1.27"), atom("1.27")]),
            ]),
            list(vec![atom("justify"), atom(justify)]),
        ]),
        kv_quoted("uuid", uuid),
    ])
}

fn build_placed_symbol_sexpr(rec: &PlacedUnitRecord<'_>, root_uuid: &str) -> SExpr {
    let comp = rec.comp;
    let unit_num = rec.unit.unit_number;
    let is_dnp = comp.assembly_bucket == AssemblyBucket::Dnp;

    let sym_uuid = deterministic_uuid(&format!("sch_sym:{}:{unit_num}", comp.id));
    let footprint = comp.footprint.as_deref().unwrap_or("");
    let raw_datasheet = resolve_component_datasheet(comp, Some(rec.sym_def));
    let datasheet = if raw_datasheet == "~" {
        ""
    } else {
        raw_datasheet
    };
    let description = rec.sym_def.property_value("Description").unwrap_or("");

    let (prop_angle, flip_lr, flip_tb) = text_transform(rec.angle, rec.kicad_mirror);
    let justify = compensate_justify("left", flip_lr, flip_tb);
    let ref_x = normalize_zero(rec.sx + 2.54);
    let ref_y = normalize_zero(rec.sy - 2.54);
    let val_x = normalize_zero(rec.sx + 2.54);
    let val_y = normalize_zero(rec.sy + 2.54);

    let mut items = vec![
        atom("symbol"),
        kv_quoted("lib_id", &rec.lib_id),
        at_xy_angle(rec.sx, rec.sy, rec.angle),
    ];
    if let Some(m) = rec.kicad_mirror {
        items.push(list(vec![atom("mirror"), atom(m.as_str())]));
    }
    items.extend([
        list(vec![atom("unit"), atom(&unit_num.to_string())]),
        list(vec![atom("exclude_from_sim"), atom("no")]),
        list(vec![
            atom("in_bom"),
            atom(if is_dnp { "no" } else { "yes" }),
        ]),
        list(vec![atom("on_board"), atom("yes")]),
        list(vec![atom("dnp"), atom(if is_dnp { "yes" } else { "no" })]),
        kv_quoted("uuid", &sym_uuid),
        sch_property_sexpr(
            "Reference",
            &comp.refdes,
            ref_x,
            ref_y,
            prop_angle,
            Some(&justify),
            false,
        ),
        sch_property_sexpr(
            "Value",
            &comp.value,
            val_x,
            val_y,
            prop_angle,
            Some(&justify),
            false,
        ),
        sch_property_sexpr("Footprint", footprint, rec.sx, rec.sy, 0, None, true),
        sch_property_sexpr("Datasheet", datasheet, rec.sx, rec.sy, 0, None, true),
        sch_property_sexpr("Description", description, rec.sx, rec.sy, 0, None, true),
    ]);

    for (key, value) in collect_component_custom_fields(comp) {
        items.push(sch_property_sexpr(
            key, value, rec.sx, rec.sy, 0, None, true,
        ));
    }

    for pg in &rec.pins {
        items.push(list(vec![
            atom("pin"),
            quoted(&pg.number),
            kv_quoted(
                "uuid",
                &deterministic_uuid(&format!("sch_pin:{}:{unit_num}:{}", comp.id, pg.number)),
            ),
        ]));
    }

    items.push(list(vec![
        atom("instances"),
        list(vec![
            atom("project"),
            quoted(""),
            list(vec![
                atom("path"),
                quoted(&format!("/{root_uuid}")),
                kv_quoted("reference", &comp.refdes),
                list(vec![atom("unit"), atom(&unit_num.to_string())]),
            ]),
        ]),
    ]));

    list(items)
}

fn build_pwr_flag_symbol_sexpr(flg_ref: &str, fx: f64, fy: f64, root_uuid: &str) -> SExpr {
    let sym_uuid = deterministic_uuid(&format!("sch_pwr_flag:{flg_ref}"));
    let pin_uuid = deterministic_uuid(&format!("sch_pwr_flag_pin:{flg_ref}"));
    list(vec![
        atom("symbol"),
        kv_quoted("lib_id", "power:PWR_FLAG"),
        at_xy_angle(fx, fy, 0),
        list(vec![atom("unit"), atom("1")]),
        list(vec![atom("exclude_from_sim"), atom("yes")]),
        list(vec![atom("in_bom"), atom("no")]),
        list(vec![atom("on_board"), atom("no")]),
        list(vec![atom("dnp"), atom("no")]),
        kv_quoted("uuid", &sym_uuid),
        sch_property_sexpr("Reference", flg_ref, fx, fy, 0, None, true),
        sch_property_sexpr(
            "Value",
            "PWR_FLAG",
            fx,
            normalize_zero(fy - 3.81),
            0,
            None,
            false,
        ),
        sch_property_sexpr("Footprint", "", fx, fy, 0, None, true),
        sch_property_sexpr("Datasheet", "", fx, fy, 0, None, true),
        sch_property_sexpr("Description", "", fx, fy, 0, None, true),
        list(vec![atom("pin"), quoted("1"), kv_quoted("uuid", &pin_uuid)]),
        list(vec![
            atom("instances"),
            list(vec![
                atom("project"),
                quoted(""),
                list(vec![
                    atom("path"),
                    quoted(&format!("/{root_uuid}")),
                    kv_quoted("reference", flg_ref),
                    list(vec![atom("unit"), atom("1")]),
                ]),
            ]),
        ]),
    ])
}

/// Serializes a flattened `SymbolDefinition` for embedding inside `.kicad_sch`'s `(lib_symbols ...)`.
///
/// Top-level symbol name is `"<Lib>:<Part>"`, while child sub-symbols are `"<Part>_<unit>_<style>"`
/// (without the `<Lib>:` prefix) as required by KiCad 10 `.kicad_sch`.
fn symbol_def_to_lib_symbol_sexpr(def: &SymbolDefinition, lib_id: &str) -> SExpr {
    let (_, part_name) = split_symbol_id(lib_id);
    let mut items = vec![atom("symbol"), quoted(lib_id)];

    if def.is_power {
        items.push(list(vec![atom("power")]));
    }
    if def.pin_numbers_hide {
        items.push(list(vec![
            atom("pin_numbers"),
            list(vec![atom("hide"), atom("yes")]),
        ]));
    }
    if def.pin_names_offset.is_some() || def.pin_names_hide {
        let mut pn = vec![atom("pin_names")];
        if let Some(offset) = def.pin_names_offset {
            pn.push(list(vec![atom("offset"), atom(&fmt_f64(offset))]));
        }
        if def.pin_names_hide {
            pn.push(list(vec![atom("hide"), atom("yes")]));
        }
        items.push(list(pn));
    }

    items.push(list(vec![atom("exclude_from_sim"), atom("no")]));
    items.push(list(vec![
        atom("in_bom"),
        atom(if def.in_bom { "yes" } else { "no" }),
    ]));
    items.push(list(vec![
        atom("on_board"),
        atom(if def.on_board { "yes" } else { "no" }),
    ]));

    for &key in STANDARD_SYMBOL_PROPS {
        if let Some(prop) = def.properties.get(key) {
            items.push(lib_property_to_sexpr(prop));
        }
    }
    for (key, prop) in &def.properties {
        if !STANDARD_SYMBOL_PROPS.contains(&key.as_str()) {
            items.push(lib_property_to_sexpr(prop));
        }
    }

    if !def.shared_graphics.is_empty() {
        let mut sub = vec![atom("symbol"), quoted(&format!("{part_name}_0_1"))];
        for g in &def.shared_graphics {
            sub.push(graphic_to_sexpr(g));
        }
        items.push(list(sub));
    }

    for unit in def.units.values() {
        let mut sub = vec![
            atom("symbol"),
            quoted(&format!(
                "{part_name}_{}_{}",
                unit.unit_number, unit.body_style
            )),
        ];
        for g in &unit.graphics {
            sub.push(graphic_to_sexpr(g));
        }
        for p in &unit.pins {
            sub.push(lib_pin_to_sexpr(p));
        }
        items.push(list(sub));
    }

    items.push(list(vec![atom("embedded_fonts"), atom("no")]));
    list(items)
}

/// Built-in stock KiCad 10 `power:PWR_FLAG` definition embedded directly inside `(lib_symbols ...)`
/// so exported schematics require zero external KiCad library lookups.
fn builtin_pwr_flag_lib_symbol_sexpr() -> SExpr {
    list(vec![
        atom("symbol"),
        quoted("power:PWR_FLAG"),
        list(vec![atom("power"), atom("global")]),
        list(vec![
            atom("pin_numbers"),
            list(vec![atom("hide"), atom("yes")]),
        ]),
        list(vec![
            atom("pin_names"),
            list(vec![atom("offset"), atom("0")]),
            list(vec![atom("hide"), atom("yes")]),
        ]),
        list(vec![atom("exclude_from_sim"), atom("no")]),
        list(vec![atom("in_bom"), atom("yes")]),
        list(vec![atom("on_board"), atom("yes")]),
        sch_property_sexpr("Reference", "#FLG", 0.0, 1.905, 0, None, true),
        sch_property_sexpr("Value", "PWR_FLAG", 0.0, 3.81, 0, None, false),
        sch_property_sexpr("Footprint", "", 0.0, 0.0, 0, None, true),
        sch_property_sexpr("Datasheet", "", 0.0, 0.0, 0, None, true),
        sch_property_sexpr(
            "Description",
            "Special symbol for telling ERC where power comes from",
            0.0,
            0.0,
            0,
            None,
            true,
        ),
        list(vec![
            atom("symbol"),
            quoted("PWR_FLAG_0_0"),
            list(vec![
                atom("pin"),
                atom(PinElectricalType::PowerOut.as_str()),
                atom("line"),
                at_xy_angle(0.0, 0.0, 90),
                list(vec![atom("length"), atom("0")]),
                list(vec![
                    atom("name"),
                    quoted(""),
                    list(vec![
                        atom("effects"),
                        list(vec![
                            atom("font"),
                            list(vec![atom("size"), atom("1.27"), atom("1.27")]),
                        ]),
                    ]),
                ]),
                list(vec![
                    atom("number"),
                    quoted("1"),
                    list(vec![
                        atom("effects"),
                        list(vec![
                            atom("font"),
                            list(vec![atom("size"), atom("1.27"), atom("1.27")]),
                        ]),
                    ]),
                ]),
            ]),
        ]),
        list(vec![
            atom("symbol"),
            quoted("PWR_FLAG_0_1"),
            list(vec![
                atom("polyline"),
                list(vec![
                    atom("pts"),
                    list(vec![atom("xy"), atom("0"), atom("0")]),
                    list(vec![atom("xy"), atom("0"), atom("1.27")]),
                    list(vec![atom("xy"), atom("-1.016"), atom("1.905")]),
                    list(vec![atom("xy"), atom("0"), atom("2.54")]),
                    list(vec![atom("xy"), atom("1.016"), atom("1.905")]),
                    list(vec![atom("xy"), atom("0"), atom("1.27")]),
                ]),
                list(vec![
                    atom("stroke"),
                    list(vec![atom("width"), atom("0")]),
                    list(vec![atom("type"), atom("default")]),
                ]),
                list(vec![atom("fill"), list(vec![atom("type"), atom("none")])]),
            ]),
        ]),
        list(vec![atom("embedded_fonts"), atom("no")]),
    ])
}

const fn text_transform(angle: i32, mirror: Option<KicadMirror>) -> (i32, bool, bool) {
    match mirror {
        Some(KicadMirror::X) => (0, false, true),
        Some(KicadMirror::Y) => (0, true, false),
        None => match angle {
            90 => (270, false, false),
            180 => (0, true, true),
            270 => (90, false, false),
            _ => (0, false, false),
        },
    }
}

fn compensate_justify(justify: &str, flip_lr: bool, flip_tb: bool) -> String {
    if !flip_lr && !flip_tb {
        return justify.to_owned();
    }
    let mut parts = Vec::new();
    for tok in justify.split_whitespace() {
        let mapped = match tok {
            "left" if flip_lr => "right",
            "right" if flip_lr => "left",
            "top" if flip_tb => "bottom",
            "bottom" if flip_tb => "top",
            other => other,
        };
        parts.push(mapped);
    }
    parts.join(" ")
}

fn sch_property_sexpr(
    name: &str,
    value: &str,
    x: f64,
    y: f64,
    angle: i32,
    justify: Option<&str>,
    hide: bool,
) -> SExpr {
    let mut effects = vec![
        atom("effects"),
        list(vec![
            atom("font"),
            list(vec![atom("size"), atom("1.27"), atom("1.27")]),
        ]),
    ];
    if let Some(j) = justify {
        let tokens: Vec<SExpr> = j
            .split_whitespace()
            .filter(|t| *t != "center")
            .map(atom)
            .collect();
        if !tokens.is_empty() {
            let mut j_list = vec![atom("justify")];
            j_list.extend(tokens);
            effects.push(list(j_list));
        }
    }
    if hide {
        effects.push(list(vec![atom("hide"), atom("yes")]));
    }
    list(vec![
        atom("property"),
        quoted(name),
        quoted(value),
        at_xy_angle(x, y, angle),
        list(effects),
    ])
}

fn lib_property_to_sexpr(prop: &SymbolProperty) -> SExpr {
    let mut effects = vec![
        atom("effects"),
        list(vec![
            atom("font"),
            list(vec![atom("size"), atom("1.27"), atom("1.27")]),
        ]),
    ];
    if prop.hide {
        effects.push(list(vec![atom("hide"), atom("yes")]));
    }
    list(vec![
        atom("property"),
        quoted(&prop.name),
        quoted(&prop.value),
        list(vec![
            atom("at"),
            atom(&fmt_f64(prop.at.x)),
            atom(&fmt_f64(prop.at.y)),
            atom(&fmt_f64(prop.angle)),
        ]),
        list(effects),
    ])
}

fn lib_pin_to_sexpr(pin: &SymbolPin) -> SExpr {
    let mut items = vec![
        atom("pin"),
        atom(pin.electrical_type.as_str()),
        atom(&pin.graphic_style.0),
        list(vec![
            atom("at"),
            atom(&fmt_f64(pin.at.x)),
            atom(&fmt_f64(pin.at.y)),
            atom(&fmt_f64(pin.angle)),
        ]),
        list(vec![atom("length"), atom(&fmt_f64(pin.length))]),
    ];
    if pin.hide {
        items.push(list(vec![atom("hide"), atom("yes")]));
    }
    items.push(list(vec![
        atom("name"),
        quoted(&pin.name),
        list(vec![
            atom("effects"),
            list(vec![
                atom("font"),
                list(vec![atom("size"), atom("1.27"), atom("1.27")]),
            ]),
        ]),
    ]));
    items.push(list(vec![
        atom("number"),
        quoted(&pin.number),
        list(vec![
            atom("effects"),
            list(vec![
                atom("font"),
                list(vec![atom("size"), atom("1.27"), atom("1.27")]),
            ]),
        ]),
    ]));
    list(items)
}

#[allow(clippy::too_many_lines)]
fn graphic_to_sexpr(g: &SymbolGraphic) -> SExpr {
    match g {
        SymbolGraphic::Polyline {
            points,
            stroke,
            fill,
        } => {
            let mut pts = vec![atom("pts")];
            for p in points {
                pts.push(list(vec![
                    atom("xy"),
                    atom(&fmt_f64(p.x)),
                    atom(&fmt_f64(p.y)),
                ]));
            }
            list(vec![
                atom("polyline"),
                list(pts),
                stroke_to_sexpr(stroke),
                fill_to_sexpr(*fill),
            ])
        }
        SymbolGraphic::Rectangle {
            start,
            end,
            stroke,
            fill,
        } => list(vec![
            atom("rectangle"),
            list(vec![
                atom("start"),
                atom(&fmt_f64(start.x)),
                atom(&fmt_f64(start.y)),
            ]),
            list(vec![
                atom("end"),
                atom(&fmt_f64(end.x)),
                atom(&fmt_f64(end.y)),
            ]),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Circle {
            center,
            radius,
            stroke,
            fill,
        } => list(vec![
            atom("circle"),
            list(vec![
                atom("center"),
                atom(&fmt_f64(center.x)),
                atom(&fmt_f64(center.y)),
            ]),
            list(vec![atom("radius"), atom(&fmt_f64(*radius))]),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Arc {
            start,
            mid,
            end,
            stroke,
            fill,
        } => list(vec![
            atom("arc"),
            list(vec![
                atom("start"),
                atom(&fmt_f64(start.x)),
                atom(&fmt_f64(start.y)),
            ]),
            list(vec![
                atom("mid"),
                atom(&fmt_f64(mid.x)),
                atom(&fmt_f64(mid.y)),
            ]),
            list(vec![
                atom("end"),
                atom(&fmt_f64(end.x)),
                atom(&fmt_f64(end.y)),
            ]),
            stroke_to_sexpr(stroke),
            fill_to_sexpr(*fill),
        ]),
        SymbolGraphic::Bezier {
            points,
            stroke,
            fill,
        } => {
            let mut pts = vec![atom("pts")];
            for p in points {
                pts.push(list(vec![
                    atom("xy"),
                    atom(&fmt_f64(p.x)),
                    atom(&fmt_f64(p.y)),
                ]));
            }
            list(vec![
                atom("bezier"),
                list(pts),
                stroke_to_sexpr(stroke),
                fill_to_sexpr(*fill),
            ])
        }
        SymbolGraphic::Text {
            text,
            at,
            angle,
            font_size,
        } => list(vec![
            atom("text"),
            quoted(text),
            list(vec![
                atom("at"),
                atom(&fmt_f64(at.x)),
                atom(&fmt_f64(at.y)),
                atom(&fmt_f64(*angle)),
            ]),
            list(vec![
                atom("effects"),
                list(vec![
                    atom("font"),
                    list(vec![
                        atom("size"),
                        atom(&fmt_f64(font_size.0)),
                        atom(&fmt_f64(font_size.1)),
                    ]),
                ]),
            ]),
        ]),
    }
}

fn stroke_to_sexpr(stroke: &Stroke) -> SExpr {
    list(vec![
        atom("stroke"),
        list(vec![atom("width"), atom(&fmt_f64(stroke.width))]),
        list(vec![atom("type"), atom(&stroke.stroke_type)]),
    ])
}

fn fill_to_sexpr(fill: FillType) -> SExpr {
    let kind = match fill {
        FillType::None => "none",
        FillType::Outline => "outline",
        FillType::Background => "background",
    };
    list(vec![atom("fill"), list(vec![atom("type"), atom(kind)])])
}

fn at_xy(x: f64, y: f64) -> SExpr {
    list(vec![atom("at"), atom(&fmt_f64(x)), atom(&fmt_f64(y))])
}

fn at_xy_angle(x: f64, y: f64, angle: i32) -> SExpr {
    list(vec![
        atom("at"),
        atom(&fmt_f64(x)),
        atom(&fmt_f64(y)),
        atom(&angle.to_string()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Net, Sourcing};

    #[test]
    fn normalize_angle_and_placement_to_kicad_cover_dihedral_group() {
        assert_eq!(normalize_angle_90(0), 0);
        assert_eq!(normalize_angle_90(90), 90);
        assert_eq!(normalize_angle_90(-90), 270);
        assert_eq!(normalize_angle_90(450), 90);
        assert_eq!(normalize_angle_90(44), 0);
        assert_eq!(normalize_angle_90(46), 90);

        assert_eq!(KicadMirror::X.as_str(), "x");
        assert_eq!(KicadMirror::Y.as_str(), "y");

        // No mirror
        let p0 = UnitPlacement {
            x: 10.16,
            y: 20.32,
            rotation_deg: 90,
            mirror_x: false,
            mirror_y: false,
        };
        assert_eq!(placement_to_kicad(p0), (10.16, 20.32, 90, None));

        // mirror_x (horizontal flip -> KiCad mirror y) with rotation 90 -> kicad_rot = 270
        let pmx = UnitPlacement {
            x: 10.16,
            y: 20.32,
            rotation_deg: 90,
            mirror_x: true,
            mirror_y: false,
        };
        assert_eq!(
            placement_to_kicad(pmx),
            (10.16, 20.32, 270, Some(KicadMirror::Y))
        );

        // mirror_y (vertical flip -> KiCad mirror x) with rotation 270 -> kicad_rot = 90
        let pmy = UnitPlacement {
            x: 10.16,
            y: 20.32,
            rotation_deg: 270,
            mirror_x: false,
            mirror_y: true,
        };
        assert_eq!(
            placement_to_kicad(pmy),
            (10.16, 20.32, 90, Some(KicadMirror::X))
        );

        // Both mirror_x & mirror_y -> pure 180° offset, no mirror
        let pboth = UnitPlacement {
            x: 10.16,
            y: 20.32,
            rotation_deg: 90,
            mirror_x: true,
            mirror_y: true,
        };
        assert_eq!(placement_to_kicad(pboth), (10.16, 20.32, 270, None));
    }

    #[test]
    fn pin_world_vector_world_and_outward_local_dir_match_kicad_transforms() {
        // Pure rotations around (10, 20) for local point (2, 3)
        assert_eq!(pin_world(10.0, 20.0, 0, None, 2.0, 3.0), (12.0, 17.0));
        assert_eq!(pin_world(10.0, 20.0, 90, None, 2.0, 3.0), (7.0, 18.0));
        assert_eq!(pin_world(10.0, 20.0, 180, None, 2.0, 3.0), (8.0, 23.0));
        assert_eq!(pin_world(10.0, 20.0, 270, None, 2.0, 3.0), (13.0, 22.0));

        // Mirrors at angle 0
        assert_eq!(
            pin_world(10.0, 20.0, 0, Some(KicadMirror::X), 2.0, 3.0),
            (12.0, 23.0)
        );
        assert_eq!(
            pin_world(10.0, 20.0, 0, Some(KicadMirror::Y), 2.0, 3.0),
            (8.0, 17.0)
        );

        // Direction vectors (cover both dx and dy components across all rotations/mirrors)
        assert_eq!(vector_world(0, None, 1.0, 0.0), (1.0, 0.0));
        assert_eq!(vector_world(90, None, 1.0, 0.0), (0.0, -1.0));
        assert_eq!(vector_world(90, None, 0.0, 1.0), (-1.0, 0.0));
        assert_eq!(vector_world(180, None, 1.0, 0.0), (-1.0, 0.0));
        assert_eq!(vector_world(180, None, 0.0, 1.0), (0.0, 1.0));
        assert_eq!(vector_world(270, None, 1.0, 0.0), (0.0, 1.0));
        assert_eq!(vector_world(0, Some(KicadMirror::X), 0.0, 1.0), (0.0, 1.0));
        assert_eq!(vector_world(0, Some(KicadMirror::Y), 1.0, 0.0), (-1.0, 0.0));

        // pt_key and normalize_zero exact boundaries
        assert_eq!(pt_key(1.27, 2.54), (1270, 2540));
        assert_eq!(normalize_zero(0.5e-9), 0.0);
        assert_eq!(normalize_zero(-0.5e-9), 0.0);
        assert_eq!(normalize_zero(1e-9), 1e-9);

        // Outward local directions (opposite of pin.angle pointing into body)
        assert_eq!(outward_local_dir(0.0), (-1.0, 0.0));
        assert_eq!(outward_local_dir(90.0), (0.0, -1.0));
        assert_eq!(outward_local_dir(180.0), (1.0, 0.0));
        assert_eq!(outward_local_dir(270.0), (0.0, 1.0));
    }

    #[test]
    fn text_transform_justify_compensation_and_property_filtering() {
        assert_eq!(text_transform(0, None), (0, false, false));
        assert_eq!(text_transform(90, None), (270, false, false));
        assert_eq!(text_transform(180, None), (0, true, true));
        assert_eq!(text_transform(270, None), (90, false, false));
        assert_eq!(text_transform(0, Some(KicadMirror::X)), (0, false, true));
        assert_eq!(text_transform(0, Some(KicadMirror::Y)), (0, true, false));

        assert_eq!(compensate_justify("left top", false, false), "left top");
        assert_eq!(
            compensate_justify("right bottom", false, false),
            "right bottom"
        );
        assert_eq!(compensate_justify("left top", true, false), "right top");
        assert_eq!(
            compensate_justify("right bottom", true, false),
            "left bottom"
        );
        assert_eq!(compensate_justify("left top", false, true), "left bottom");
        assert_eq!(compensate_justify("right bottom", false, true), "right top");
        assert_eq!(compensate_justify("right bottom", true, true), "left top");
        assert_eq!(compensate_justify("center", true, true), "center");

        // Never emit `(justify center)`
        let prop_center = sch_property_sexpr("Value", "10k", 0.0, 0.0, 0, Some("center"), false);
        assert!(!prop_center.to_kicad_string().contains("justify"));

        let prop_left = sch_property_sexpr("Value", "10k", 0.0, 0.0, 0, Some("left center"), true);
        let prop_left_str = prop_left.to_kicad_string();
        assert!(prop_left_str.contains("(justify left)"));
        assert!(prop_left_str.contains("(hide yes)"));
        assert!(!prop_left_str.contains("center"));
    }

    #[test]
    fn emit_pin_net_stub_covers_horizontal_vertical_mid_collision_and_side_boundary() {
        let make_pg = |out_dx: f64, out_dy: f64| PlacedPinGeom {
            number: "1".to_owned(),
            wx: 10.16,
            wy: 20.32,
            out_dx,
            out_dy,
            state: PinState::Connected {
                net: "SIG".to_owned(),
            },
        };

        // End-point collision fallback (left-facing)
        let pg_left = make_pg(-1.0, 0.0);
        let mut occupied = HashSet::new();
        occupied.insert(pt_key(10.16 - PIN_STUB_MM, 20.32));
        let mut wires = Vec::new();
        let (lx, ly, side) = emit_pin_net_stub(&pg_left, &mut occupied, &mut wires, "seed");
        assert!((lx - 10.16).abs() < 1e-6);
        assert!((ly - 20.32).abs() < 1e-6);
        assert_eq!(side, LabelSide::Left);
        assert_eq!(wires.len(), 0);

        // Mid-point collision fallback (horizontal)
        occupied.clear();
        occupied.insert(pt_key(10.16 - PIN_STUB_MM * 0.5, 20.32));
        let (mid_x, mid_y, _) = emit_pin_net_stub(&pg_left, &mut occupied, &mut wires, "seed");
        assert!((mid_x - 10.16).abs() < 1e-6);
        assert!((mid_y - 20.32).abs() < 1e-6);
        assert_eq!(wires.len(), 0);

        // Clear horizontal stub
        occupied.clear();
        let (lx2, ly2, side2) = emit_pin_net_stub(&pg_left, &mut occupied, &mut wires, "seed");
        assert!((lx2 - (10.16 - PIN_STUB_MM)).abs() < 1e-6);
        assert!((ly2 - 20.32).abs() < 1e-6);
        assert_eq!(side2, LabelSide::Left);
        assert_eq!(wires.len(), 1);

        // Vertical downward stub + mid-point collision check
        let pg_down = make_pg(0.0, 1.0);
        occupied.clear();
        occupied.insert(pt_key(10.16, 20.32 + PIN_STUB_MM * 0.5));
        wires.clear();
        let (vert_x, vert_y, vside) = emit_pin_net_stub(&pg_down, &mut occupied, &mut wires, "v");
        assert!((vert_x - 10.16).abs() < 1e-6);
        assert!((vert_y - 20.32).abs() < 1e-6);
        assert_eq!(vside, LabelSide::Right);
        assert_eq!(wires.len(), 0);

        occupied.clear();
        let (vx2, vy2, _) = emit_pin_net_stub(&pg_down, &mut occupied, &mut wires, "v");
        assert!((vx2 - 10.16).abs() < 1e-6);
        assert!((vy2 - (20.32 + PIN_STUB_MM)).abs() < 1e-6);
        assert_eq!(wires.len(), 1);

        // Boundary check: out_dx == -0.5 is NOT < -0.5 -> LabelSide::Right
        let pg_boundary = make_pg(-0.5, 0.0);
        occupied.clear();
        let (_, _, bside) = emit_pin_net_stub(&pg_boundary, &mut occupied, &mut wires, "b");
        assert_eq!(bside, LabelSide::Right);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn symbol_graphics_and_lib_symbol_flags_serialize_cleanly() {
        let mut props = BTreeMap::new();
        props.insert(
            "Reference".to_owned(),
            SymbolProperty {
                name: "Reference".to_owned(),
                value: "U".to_owned(),
                at: Point { x: 0.0, y: 2.54 },
                angle: 0.0,
                hide: false,
            },
        );
        props.insert(
            "ki_keywords".to_owned(),
            SymbolProperty {
                name: "ki_keywords".to_owned(),
                value: "test".to_owned(),
                at: Point { x: 0.0, y: 0.0 },
                angle: 0.0,
                hide: true,
            },
        );

        let all_graphics = vec![
            SymbolGraphic::Polyline {
                points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 2.54, y: 0.0 }],
                stroke: Stroke::default(),
                fill: FillType::None,
            },
            SymbolGraphic::Rectangle {
                start: Point { x: -2.54, y: 2.54 },
                end: Point { x: 2.54, y: -2.54 },
                stroke: Stroke::default(),
                fill: FillType::Outline,
            },
            SymbolGraphic::Circle {
                center: Point { x: 0.0, y: 0.0 },
                radius: 1.27,
                stroke: Stroke::default(),
                fill: FillType::Background,
            },
            SymbolGraphic::Arc {
                start: Point { x: 0.0, y: 1.27 },
                mid: Point { x: 1.27, y: 0.0 },
                end: Point { x: 0.0, y: -1.27 },
                stroke: Stroke::default(),
                fill: FillType::None,
            },
            SymbolGraphic::Bezier {
                points: vec![
                    Point { x: 0.0, y: 0.0 },
                    Point { x: 1.0, y: 1.0 },
                    Point { x: 2.0, y: 1.0 },
                    Point { x: 3.0, y: 0.0 },
                ],
                stroke: Stroke::default(),
                fill: FillType::None,
            },
            SymbolGraphic::Text {
                text: "HELLO".to_owned(),
                at: Point { x: 0.0, y: 0.0 },
                angle: 0.0,
                font_size: (1.27, 1.27),
            },
        ];

        let mut units = BTreeMap::new();
        units.insert(
            1,
            SymbolUnit {
                unit_number: 1,
                body_style: 1,
                graphics: all_graphics.clone(),
                pins: vec![SymbolPin {
                    number: "1".to_owned(),
                    name: "P1".to_owned(),
                    electrical_type: PinElectricalType::Passive,
                    graphic_style: PinGraphicStyle::default(),
                    at: Point { x: -5.08, y: 0.0 },
                    angle: 0.0,
                    length: 2.54,
                    hide: true,
                }],
            },
        );

        let def = SymbolDefinition {
            symbol_id: "TestLib:AllShapes".to_owned(),
            is_power: true,
            in_bom: false,
            on_board: false,
            pin_names_offset: Some(0.508),
            pin_names_hide: true,
            pin_numbers_hide: true,
            properties: props,
            shared_graphics: all_graphics,
            units,
        };

        let s = symbol_def_to_lib_symbol_sexpr(&def, "TestLib:AllShapes").to_kicad_string();
        assert!(SExpr::parse(&s).is_ok());
        assert!(s.contains("(power)"));
        assert!(s.contains("(pin_numbers (hide yes))"));
        assert!(s.contains("(pin_names (offset 0.508) (hide yes))"));
        assert!(s.contains("(in_bom no)"));
        assert!(s.contains("(on_board no)"));
        assert!(s.contains("\"AllShapes_0_1\""));
        assert!(s.contains("\"AllShapes_1_1\""));
        assert!(s.contains("(polyline"));
        assert!(s.contains("(rectangle"));
        assert!(s.contains("(circle"));
        assert!(s.contains("(arc"));
        assert!(s.contains("(bezier"));
        assert!(s.contains("(text \"HELLO\""));
        assert!(s.contains("(fill (type outline))"));
        assert!(s.contains("(fill (type background))"));
        assert!(s.contains("(fill (type none))"));
        assert!(s.contains("\"ki_keywords\""));

        // Verify `pin_names_offset.is_some() || pin_names_hide` handles each arm independently
        let mut def_offset_only = def.clone();
        def_offset_only.pin_names_hide = false;
        let s_off =
            symbol_def_to_lib_symbol_sexpr(&def_offset_only, "TestLib:Off").to_kicad_string();
        assert!(s_off.contains("(pin_names (offset 0.508))"));

        let mut def_hide_only = def;
        def_hide_only.pin_names_offset = None;
        def_hide_only.pin_names_hide = true;
        let s_hide =
            symbol_def_to_lib_symbol_sexpr(&def_hide_only, "TestLib:Hide").to_kicad_string();
        assert!(s_hide.contains("(pin_names (hide yes))"));
    }

    #[test]
    fn synthesize_fallback_symbol_places_pins_and_properties_precisely() {
        let comp = Component::new(
            "U9",
            "Custom:Tri",
            "TRI",
            None,
            AssemblyBucket::BasicSmd,
            Sourcing::default(),
            vec![Unit::new(
                1,
                None,
                None,
                vec![
                    Pin::new("1", "A", PinElectricalType::Input),
                    Pin::new("2", "B", PinElectricalType::Input),
                    Pin::new("3", "Y", PinElectricalType::Output),
                ],
            )],
        );
        let def = synthesize_fallback_symbol("Custom:Tri", &comp);
        let u1 = &def.units[&1];
        // pin_count = 3 -> half_h = 3.81; rectangle spans (-5.08, 3.81)..(5.08, -3.81)
        assert_eq!(
            u1.graphics[0],
            SymbolGraphic::Rectangle {
                start: Point { x: -5.08, y: 3.81 },
                end: Point { x: 5.08, y: -3.81 },
                stroke: Stroke::default(),
                fill: FillType::Background,
            }
        );
        // pins at x = -7.62, y = 2.54, 0.0, -2.54
        assert_eq!(u1.pins.len(), 3);
        assert_eq!(u1.pins[0].at, Point { x: -7.62, y: 2.54 });
        assert_eq!(u1.pins[1].at, Point { x: -7.62, y: 0.0 });
        assert_eq!(u1.pins[2].at, Point { x: -7.62, y: -2.54 });
        assert_eq!(def.properties["Value"].at, Point { x: 0.0, y: -5.08 });
        assert_eq!(def.properties["Reference"].at, Point { x: 0.0, y: 5.08 });

        // pin_count = 2 -> half_h = 2.54; pin 1 at y = 1.27, pin 2 at y = -1.27
        let comp2 = Component::new(
            "R9",
            "Custom:Two",
            "TWO",
            None,
            AssemblyBucket::BasicSmd,
            Sourcing::default(),
            vec![Unit::new(
                1,
                None,
                None,
                vec![
                    Pin::new("1", "1", PinElectricalType::Passive),
                    Pin::new("2", "2", PinElectricalType::Passive),
                ],
            )],
        );
        let def2 = synthesize_fallback_symbol("Custom:Two", &comp2);
        assert_eq!(def2.units[&1].pins[0].at, Point { x: -7.62, y: 1.27 });
        assert_eq!(def2.units[&1].pins[1].at, Point { x: -7.62, y: -1.27 });
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn auto_layout_coordinates_partial_layout_pwr_flags_and_datasheet_exactness() {
        let mut circuit = Circuit::new("multi_block");
        for name in ["b1", "b2", "b3", "b4"] {
            circuit.blocks.push(Block::new(name, None, None));
        }
        circuit
            .nets
            .push(Net::power_rail("GND", Some("Power"), true));
        circuit
            .nets
            .push(Net::power_rail("VCC", Some("Power"), true));
        circuit
            .nets
            .push(Net::power_rail("UNUSED_RAIL", Some("Power"), true));

        let make_comp = |refdes: &str, block: Option<&str>, net: &str, ds: Option<&str>| {
            let mut p1 = Pin::new("1", "A", PinElectricalType::Passive);
            p1.state = PinState::Connected {
                net: net.to_owned(),
            };
            Component::new(
                refdes,
                "Device:R",
                "1k",
                Some("Resistor_SMD:R_0603_1608Metric"),
                AssemblyBucket::BasicSmd,
                Sourcing {
                    datasheet_url: ds.map(str::to_owned),
                    ..Sourcing::default()
                },
                vec![Unit::new(1, None, block, vec![p1])],
            )
        };

        // 5 units in b1 -> wraps to 2 rows (4 cols x 2 rows)
        for i in 1..=5 {
            circuit
                .components
                .push(make_comp(&format!("R{i}"), Some("b1"), "VCC", None));
        }
        circuit.components.push(make_comp(
            "R6",
            Some("b2"),
            "GND",
            Some("https://example.com/r6.pdf"),
        ));
        circuit
            .components
            .push(make_comp("R7", Some("b3"), "VCC", Some("~")));
        circuit
            .components
            .push(make_comp("R8", Some("b4"), "GND", None));
        circuit
            .components
            .push(make_comp("R9", Some("ad_hoc_block"), "VCC", None));
        circuit.components.push(make_comp("R10", None, "GND", None));

        let comps: Vec<&Component> = circuit.components.iter().collect();
        let (placements, layout_cnt, auto_cnt) = resolve_unit_placements(&circuit, &comps, None);
        assert_eq!(layout_cnt, 0);
        assert_eq!(auto_cnt, 10);

        let r1_u = &circuit.components[0].units[0].id;
        let r2_u = &circuit.components[1].units[0].id;
        let r5_u = &circuit.components[4].units[0].id;
        let r6_u = &circuit.components[5].units[0].id;
        let r8_u = &circuit.components[7].units[0].id;

        // b1: cols=4, rows=2 -> R1=(30.48, 30.48), R2=(30.48+45.72, 30.48), R5=(30.48, 30.48+35.56)
        assert!((placements[r1_u].x - AUTO_ORIGIN_X_MM).abs() < 1e-6);
        assert!((placements[r1_u].y - AUTO_ORIGIN_Y_MM).abs() < 1e-6);
        assert!((placements[r2_u].x - (AUTO_ORIGIN_X_MM + AUTO_COL_PITCH_MM)).abs() < 1e-6);
        assert!((placements[r5_u].x - AUTO_ORIGIN_X_MM).abs() < 1e-6);
        assert!((placements[r5_u].y - (AUTO_ORIGIN_Y_MM + AUTO_ROW_PITCH_MM)).abs() < 1e-6);

        // b2 starts after b1 width (4 * AUTO_COL_PITCH_MM + BLOCK_GAP_MM)
        let expected_b2_x = snap_to_grid(
            AUTO_ORIGIN_X_MM + 4.0 * AUTO_COL_PITCH_MM + BLOCK_GAP_MM,
            SCHEMATIC_GRID_MM,
        );
        assert!((placements[r6_u].x - expected_b2_x).abs() < 1e-6);

        // b4 wraps to row 2 after 3 blocks (row_max_height = 2 * AUTO_ROW_PITCH_MM)
        let expected_b4_y = snap_to_grid(
            AUTO_ORIGIN_Y_MM + 2.0 * AUTO_ROW_PITCH_MM + BLOCK_GAP_MM,
            SCHEMATIC_GRID_MM,
        );
        assert!((placements[r8_u].x - AUTO_ORIGIN_X_MM).abs() < 1e-6);
        assert!((placements[r8_u].y - expected_b4_y).abs() < 1e-6);

        // Partial layout: R1 placed at y=101.6 -> auto-placed R2 starts at 101.6 + AUTO_ROW_PITCH_MM
        let mut partial = SheetLayout::default();
        partial.units.insert(
            r1_u.clone(),
            UnitPlacement {
                x: 50.8,
                y: 101.6,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
        let (p_map, p_layout, p_auto) = resolve_unit_placements(&circuit, &comps, Some(&partial));
        assert_eq!(p_layout, 1);
        assert_eq!(p_auto, 9);
        let expected_partial_y = snap_to_grid(101.6 + AUTO_ROW_PITCH_MM, SCHEMATIC_GRID_MM);
        assert!((p_map[r2_u].y - expected_partial_y).abs() < 1e-6);

        // Render schematic and verify exact PWR_FLAG coordinates, stub wire, Reference/Value offsets, and Datasheet
        let symbols = SymbolLibrary::new();
        let (sch, stats) = render_kicad_schematic(&circuit, &symbols, None, "multi_block");
        assert_eq!(stats.unit_count, 10);
        // Only GND and VCC have connected pins; UNUSED_RAIL must not emit a dangling PWR_FLAG.
        assert_eq!(stats.pwr_flag_count, 2);
        assert!(SExpr::parse(&sch).is_ok());

        // R1 at (30.48, 30.48) -> Reference at (33.02, 27.94), Value at (33.02, 33.02)
        assert!(sch.contains("(property \"Reference\" \"R1\"\n\t\t\t(at 33.02 27.94 0)"));
        assert!(sch.contains("(property \"Value\" \"1k\"\n\t\t\t(at 33.02 33.02 0)"));
        // All components are BasicSmd -> zero (dnp yes) instances on the sheet
        assert!(sch.contains("(dnp no)"));
        assert!(!sch.contains("(dnp yes)"));
        assert!(sch.contains("(in_bom yes)"));
        // Datasheet "~" normalized to "", real URL preserved
        assert!(sch.contains("(property \"Datasheet\" \"https://example.com/r6.pdf\""));
        assert!(!sch.contains("(property \"Datasheet\" \"~\""));

        // Circuit with zero externally driven power rails must NOT embed power:PWR_FLAG
        let empty_circuit = Circuit::new("no_power");
        let (empty_sch, empty_stats) =
            render_kicad_schematic(&empty_circuit, &symbols, None, "no_power");
        assert_eq!(empty_stats.pwr_flag_count, 0);
        assert!(!empty_sch.contains("power:PWR_FLAG"));

        // Exact PWR_FLAG row coordinates (max_y = expected_b4_y, then + PWR_FLAG_ROW_OFFSET_MM)
        let expected_flg_y =
            snap_to_grid(expected_b4_y + PWR_FLAG_ROW_OFFSET_MM, SCHEMATIC_GRID_MM);
        let flg1_x = AUTO_ORIGIN_X_MM;
        let flg2_x = snap_to_grid(AUTO_ORIGIN_X_MM + PWR_FLAG_PITCH_MM, SCHEMATIC_GRID_MM);
        let flg1_end_x = snap_to_grid(flg1_x + PIN_STUB_MM, SCHEMATIC_GRID_MM);
        assert!(sch.contains(&format!(
            "(at {} {} 0)",
            fmt_f64(flg1_x),
            fmt_f64(expected_flg_y)
        )));
        assert!(sch.contains(&format!(
            "(at {} {} 0)",
            fmt_f64(flg2_x),
            fmt_f64(expected_flg_y)
        )));
        assert!(sch.contains(&format!(
            "(xy {} {}) (xy {} {})",
            fmt_f64(flg1_x),
            fmt_f64(expected_flg_y),
            fmt_f64(flg1_end_x),
            fmt_f64(expected_flg_y)
        )));
    }
}
