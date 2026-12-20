//! Precomputed vector scene cache (`SceneCache`) derived from `Circuit`, `SymbolLibrary`,
//! and `SheetLayout` for fast, borrow-conflict-free `gpui::canvas` painting and hit-testing.

use std::collections::{BTreeMap, HashMap, HashSet};

use netloom_core::model::{AssemblyBucket, Circuit, PinState, SheetLayout, UnitPlacement};
use netloom_core::symbol::{
    FillType, Point, SymbolDefinition, SymbolGraphic, SymbolLibrary, SymbolPin,
};

use crate::geometry::{
    WorldPoint, WorldRect, compute_unit_world_bounds, tessellate_arc_local,
    tessellate_bezier_local, tessellate_circle_local, transform_local_point, transform_pin,
};
use crate::router::RouteCache;
use crate::selection::{HitTarget, PinRef};

/// Visual classification of a Power Rail symbol rendered at a Pin tip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSymbolKind {
    /// Ground symbol (three horizontal descending bars).
    Ground,
    /// Positive supply rail symbol (bar / upward arrow).
    PositiveSupply,
    /// Negative supply rail symbol (bar / downward arrow).
    NegativeSupply,
}

impl PowerSymbolKind {
    /// Classifies a Power Rail net name into its conventional schematic symbol style.
    pub fn from_net_name(name: &str) -> Self {
        let upper = name.to_ascii_uppercase();
        if upper.contains("GND") || upper == "0V" || upper == "VSS" || upper == "AGND" {
            Self::Ground
        } else if upper.starts_with('-') || upper.contains("VEE") || upper.contains("NEG") {
            Self::NegativeSupply
        } else {
            Self::PositiveSupply
        }
    }
}

/// Pre-transformed world-space vector primitive ready for canvas painting.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderedGraphic {
    /// Polyline (or tessellated arc/circle/bezier/rectangle) in world space.
    Polyline {
        /// Ordered world-space vertices.
        points: Vec<WorldPoint>,
        /// Whether the path is closed.
        closed: bool,
        /// Stroke width in mm.
        stroke_width_mm: f64,
        /// Interior fill mode.
        fill: FillType,
    },
    /// Static text embedded in a symbol body.
    Text {
        /// Text string.
        text: String,
        /// World-space anchor position.
        at: WorldPoint,
        /// Font height in mm.
        font_height_mm: f64,
    },
}

/// Pre-transformed world-space Pin ready for painting and inspection.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedPin {
    /// Pin number (e.g., `"1"`, `"3"`, `"TN"`).
    pub number: String,
    /// Pin name (e.g., `"+"`, `"-"`, `"V+"`, `"V-"`). Empty or `"~"` is hidden.
    pub name: String,
    /// Graphic style token (e.g., `"line"`, `"inverted"`, `"clock"`).
    pub graphic_style: String,
    /// Outer electrical connection tip in world space.
    pub connection_point: WorldPoint,
    /// Inner symbol-body endpoint in world space.
    pub body_point: WorldPoint,
    /// Unit vector pointing inward toward the symbol body (Y-down).
    pub inward_dir: (f64, f64),
    /// Unit vector pointing outward away from the symbol body (Y-down).
    pub outward_dir: (f64, f64),
    /// Pin connection state from the Circuit model.
    pub state: PinState,
    /// If connected to a Power Rail net, carries `(net_name, PowerSymbolKind)`.
    pub power_rail: Option<(String, PowerSymbolKind)>,
    /// Whether this individual pin is hidden in the symbol definition.
    pub hide: bool,
    /// Whether pin numbers are hidden on the parent symbol.
    pub hide_number: bool,
    /// Whether pin names are hidden on the parent symbol.
    pub hide_name: bool,
    /// Pin name inward offset from `body_point` in mm.
    pub name_offset_mm: f64,
}

/// Pre-transformed scene data for one placed `Unit`.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitScene {
    /// Stable `Unit::id` (`unt_...`).
    pub unit_id: String,
    /// Owning `Component::id` (`cmp_...`).
    pub component_id: String,
    /// Component reference designator (e.g., `"U1"`, `"R1"`).
    pub refdes: String,
    /// Display label including multi-unit suffix (e.g., `"U1A"`, `"U1E"`, `"R1"`).
    pub display_refdes: String,
    /// Component value (e.g., `"TL074HIDR"`, `"100k"`).
    pub value: String,
    /// Owning Block name, if any.
    pub block_name: Option<String>,
    /// Fabrication Assembly Bucket.
    pub assembly_bucket: AssemblyBucket,
    /// Active 2D placement and rotation.
    pub placement: UnitPlacement,
    /// World-space bounding box covering body graphics and pins.
    pub bounds: WorldRect,
    /// Tight world-space bounding box covering the symbol body graphics only (obstacle for A* router).
    pub body_bounds: WorldRect,
    /// Pre-transformed vector graphics (shared unit-0 + unit-specific).
    pub graphics: Vec<RenderedGraphic>,
    /// Pre-transformed Pins for this Unit.
    pub pins: Vec<RenderedPin>,
    /// True if the symbol definition was missing from `<board>.symbols.kicad_sym`.
    pub missing_symbol: bool,
}

/// Visual backdrop region grouping all Units belonging to a named `Block`.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockRegion {
    /// Block name.
    pub name: String,
    /// Optional human-readable description.
    pub description: Option<String>,
    /// Padded world-space bounding box enclosing all Units in this Block.
    pub bounds: WorldRect,
    /// Number of Units in this Block.
    pub unit_count: usize,
}

/// Immutable, `Rc`-shareable scene cache rebuilt whenever `Circuit` or `SheetLayout` changes.
#[derive(Debug, Clone)]
pub struct SceneCache {
    /// Layout version used to build this cache.
    pub layout_version: u64,
    /// Ordered list of all rendered Units.
    pub units: Vec<UnitScene>,
    /// Fast lookup from `unit_id` to index in `units`.
    pub unit_index: HashMap<String, usize>,
    /// Visual bounding regions for each populated Block.
    pub blocks: Vec<BlockRegion>,
    /// Bounding box enclosing the entire schematic (Units, Blocks, and routed Nets).
    pub world_bounds: WorldRect,
    /// Cached obstacle-avoiding orthogonal A* routes for all multi-pin signal Nets.
    pub routes: RouteCache,
    /// Total number of No-Connect markers in the scene.
    pub no_connect_count: usize,
    /// Total number of Power Rail pin attachments in the scene.
    pub power_rail_pin_count: usize,
}

impl SceneCache {
    /// Builds a complete world-space `SceneCache` from the authoritative `Circuit`,
    /// flattened `SymbolLibrary`, and `SheetLayout`, routing all signal Nets from scratch.
    pub fn build(
        circuit: &Circuit,
        symbols: &SymbolLibrary,
        layout: &SheetLayout,
        layout_version: u64,
    ) -> Self {
        Self::build_internal(None, circuit, symbols, layout, layout_version)
    }

    /// Incrementally rebuilds `SceneCache` from `prev` after a Sheet Layout edit,
    /// invalidating and re-routing only Nets affected by moved or rotated Units.
    pub fn rebuild_incremental(
        prev: &Self,
        circuit: &Circuit,
        symbols: &SymbolLibrary,
        layout: &SheetLayout,
        layout_version: u64,
    ) -> Self {
        Self::build_internal(Some(prev), circuit, symbols, layout, layout_version)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn build_internal(
        prev: Option<&Self>,
        circuit: &Circuit,
        symbols: &SymbolLibrary,
        layout: &SheetLayout,
        layout_version: u64,
    ) -> Self {
        let power_rails: HashMap<&str, PowerSymbolKind> = circuit
            .nets
            .iter()
            .filter(|n| n.power_rail.is_some())
            .map(|n| (n.name.as_str(), PowerSymbolKind::from_net_name(&n.name)))
            .collect();

        let block_descriptions: HashMap<&str, Option<&str>> = circuit
            .blocks
            .iter()
            .map(|b| (b.name.as_str(), b.description.as_deref()))
            .collect();

        let mut units = Vec::new();
        let mut unit_index = HashMap::new();
        let mut block_bounds: BTreeMap<String, (WorldRect, usize)> = BTreeMap::new();
        let mut world_bounds: Option<WorldRect> = None;
        let mut no_connect_count = 0_usize;
        let mut power_rail_pin_count = 0_usize;

        for component in &circuit.components {
            let def = symbols.get(&component.symbol_id);
            let multi_unit = component.units.len() > 1;

            for unit in &component.units {
                let placement = layout
                    .units
                    .get(&unit.id)
                    .copied()
                    .unwrap_or(UnitPlacement {
                        x: 0.0,
                        y: 0.0,
                        rotation_deg: 0,
                        mirror_x: false,
                        mirror_y: false,
                    });

                let display_refdes = if multi_unit {
                    match &unit.name {
                        Some(suffix) if !suffix.is_empty() => {
                            format!("{}{}", component.refdes, suffix)
                        }
                        _ => format!("{}.{}", component.refdes, unit.unit_number),
                    }
                } else {
                    component.refdes.clone()
                };

                let bounds = compute_unit_world_bounds(def, unit.unit_number, placement);

                let mut graphics = Vec::new();
                let mut pins = Vec::new();

                if let Some(sym_def) = def {
                    append_symbol_graphics(&sym_def.shared_graphics, placement, &mut graphics);
                    if let Some(sym_unit) = sym_def.units.get(&unit.unit_number) {
                        append_symbol_graphics(&sym_unit.graphics, placement, &mut graphics);
                        pins = build_rendered_pins(
                            sym_def,
                            sym_def.unit_pins(unit.unit_number),
                            &unit.pins,
                            placement,
                            &power_rails,
                            &mut no_connect_count,
                            &mut power_rail_pin_count,
                        );
                    }
                } else {
                    // Fallback placeholder box when a symbol definition is missing from the lockfile.
                    let half = 3.81;
                    graphics.push(RenderedGraphic::Polyline {
                        points: vec![
                            WorldPoint::new(placement.x - half, placement.y - half),
                            WorldPoint::new(placement.x + half, placement.y - half),
                            WorldPoint::new(placement.x + half, placement.y + half),
                            WorldPoint::new(placement.x - half, placement.y + half),
                            WorldPoint::new(placement.x - half, placement.y - half),
                        ],
                        closed: true,
                        stroke_width_mm: 0.254,
                        fill: FillType::Background,
                    });
                }

                // Expand overall world bounds and block bounds only for valid in-range Units
                // so one corrupt Unit cannot poison ObstacleMap, MinimapTransform, or block focus.
                let unit_in_range = bounds.is_valid()
                    && crate::router::GridPoint::try_from_world(WorldPoint::new(
                        bounds.min_x,
                        bounds.min_y,
                    ))
                    .is_ok()
                    && crate::router::GridPoint::try_from_world(WorldPoint::new(
                        bounds.max_x,
                        bounds.max_y,
                    ))
                    .is_ok();
                if unit_in_range {
                    let padded_unit = bounds.padded(5.0);
                    if padded_unit.is_valid() {
                        match &mut world_bounds {
                            Some(wb) => wb.expand_rect(padded_unit),
                            None => world_bounds = Some(padded_unit),
                        }
                    }

                    if let Some(ref block_name) = unit.block {
                        block_bounds
                            .entry(block_name.clone())
                            .and_modify(|(rect, count)| {
                                rect.expand_rect(bounds);
                                *count += 1;
                            })
                            .or_insert((bounds, 1));
                    }
                }

                let body_bounds = compute_body_bounds(&graphics, &pins, placement);

                let idx = units.len();
                unit_index.insert(unit.id.clone(), idx);
                units.push(UnitScene {
                    unit_id: unit.id.clone(),
                    component_id: component.id.clone(),
                    refdes: component.refdes.clone(),
                    display_refdes,
                    value: component.value.clone(),
                    block_name: unit.block.clone(),
                    assembly_bucket: component.assembly_bucket,
                    placement,
                    bounds,
                    body_bounds,
                    graphics,
                    pins,
                    missing_symbol: def.is_none(),
                });
            }
        }

        // Preserve Circuit block ordering for deterministic painting.
        let mut blocks = Vec::new();
        for b in &circuit.blocks {
            if let Some((rect, count)) = block_bounds.remove(&b.name) {
                blocks.push(BlockRegion {
                    name: b.name.clone(),
                    description: b.description.clone(),
                    bounds: rect.padded(7.5),
                    unit_count: count,
                });
            }
        }
        for (name, (rect, count)) in block_bounds {
            let description = block_descriptions
                .get(name.as_str())
                .and_then(|d| (*d).map(str::to_owned));
            blocks.push(BlockRegion {
                name,
                description,
                bounds: rect.padded(7.5),
                unit_count: count,
            });
        }

        let mut world_bounds =
            world_bounds.unwrap_or_else(|| WorldRect::new(-50.0, -40.0, 50.0, 40.0));

        let routes = if let Some(prev_scene) = prev {
            let changed_units = diff_changed_units(prev_scene, &units);
            RouteCache::update_incremental(
                &prev_scene.routes,
                &units,
                &changed_units,
                world_bounds,
                layout_version,
            )
        } else {
            RouteCache::build_all(&units, world_bounds, layout_version)
        };

        for routed in routes.nets.values() {
            world_bounds.expand_rect(routed.bounds.padded(4.0));
        }

        Self {
            layout_version,
            units,
            unit_index,
            blocks,
            world_bounds,
            routes,
            no_connect_count,
            power_rail_pin_count,
        }
    }

    /// Hit-tests `world_pt` against all visible Pins (including Power Rail stubs) within `tolerance_mm`.
    pub fn hit_test_pin(&self, world_pt: WorldPoint, tolerance_mm: f64) -> Option<PinRef> {
        let mut best: Option<(PinRef, f64)> = None;
        for unit in self.units.iter().rev() {
            if !unit.bounds.padded(tolerance_mm + 5.0).contains(world_pt) {
                continue;
            }
            for pin in &unit.pins {
                if pin.hide {
                    continue;
                }
                let mut dist = pin.connection_point.distance_to(world_pt);
                if pin.power_rail.is_some() {
                    // Allow clicking anywhere along the short power rail symbol stub.
                    let stub_end = WorldPoint::new(
                        pin.connection_point.x + pin.outward_dir.0 * 4.0,
                        pin.connection_point.y + pin.outward_dir.1 * 4.0,
                    );
                    dist = dist.min(point_to_segment_distance(
                        world_pt,
                        pin.connection_point,
                        stub_end,
                    ));
                }
                if dist <= tolerance_mm && best.as_ref().is_none_or(|(_, bd)| dist < *bd) {
                    let net_name = match &pin.state {
                        PinState::Connected { net } => Some(net.clone()),
                        _ => None,
                    };
                    best = Some((
                        PinRef {
                            unit_id: unit.unit_id.clone(),
                            component_id: unit.component_id.clone(),
                            refdes: unit.refdes.clone(),
                            display_refdes: unit.display_refdes.clone(),
                            pin_number: pin.number.clone(),
                            pin_name: pin.name.clone(),
                            net_name,
                        },
                        dist,
                    ));
                }
            }
        }
        best.map(|(pin_ref, _)| pin_ref)
    }

    /// Hit-tests `world_pt` against all routed Net wire segments within `tolerance_mm`.
    pub fn hit_test_net(&self, world_pt: WorldPoint, tolerance_mm: f64) -> Option<&str> {
        self.routes.hit_test_net(world_pt, tolerance_mm)
    }

    /// Unified click hit-test with priority: `Pin` → `Net` wire → `Unit` body.
    pub fn hit_test(
        &self,
        world_pt: WorldPoint,
        pin_tolerance_mm: f64,
        wire_tolerance_mm: f64,
    ) -> Option<HitTarget> {
        if let Some(pin) = self.hit_test_pin(world_pt, pin_tolerance_mm) {
            return Some(HitTarget::Pin(pin));
        }
        if let Some(net_name) = self.hit_test_net(world_pt, wire_tolerance_mm) {
            return Some(HitTarget::Net {
                net_name: net_name.to_owned(),
            });
        }
        if let Some(unit_id) = self.hit_test_unit(world_pt)
            && let Some(&idx) = self.unit_index.get(unit_id)
        {
            let u = &self.units[idx];
            return Some(HitTarget::Unit {
                unit_id: u.unit_id.clone(),
                component_id: u.component_id.clone(),
            });
        }
        None
    }

    /// Hit-tests `world_pt` against all Units, returning the topmost hit `unit_id`.
    ///
    /// Uses a small padding (`1.8` mm) around each Unit's bounding box for ergonomic clicking.
    pub fn hit_test_unit(&self, world_pt: WorldPoint) -> Option<&str> {
        // Iterate in reverse paint order so visually topmost units win.
        for unit in self.units.iter().rev() {
            if unit.bounds.padded(1.8).contains(world_pt) {
                return Some(&unit.unit_id);
            }
        }
        None
    }

    /// Returns the `unit_id`s of all Units whose bounding boxes intersect `selection_rect`.
    pub fn units_in_rect(&self, selection_rect: WorldRect) -> Vec<String> {
        self.units
            .iter()
            .filter(|u| u.bounds.intersects(selection_rect))
            .map(|u| u.unit_id.clone())
            .collect()
    }

    /// Returns `(unit_id, component_id)` pairs for all Units intersecting `selection_rect`.
    pub fn units_with_components_in_rect(
        &self,
        selection_rect: WorldRect,
    ) -> Vec<(String, String)> {
        self.units
            .iter()
            .filter(|u| u.bounds.intersects(selection_rect))
            .map(|u| (u.unit_id.clone(), u.component_id.clone()))
            .collect()
    }
}

fn diff_changed_units(prev: &SceneCache, current_units: &[UnitScene]) -> HashSet<String> {
    let mut changed = HashSet::new();
    let mut seen_prev = HashSet::with_capacity(current_units.len());

    for u in current_units {
        seen_prev.insert(u.unit_id.as_str());
        match prev.unit_index.get(&u.unit_id) {
            Some(&prev_idx) => {
                let prev_u = &prev.units[prev_idx];
                if prev_u.placement != u.placement
                    || prev_u.pins != u.pins
                    || prev_u.body_bounds != u.body_bounds
                {
                    changed.insert(u.unit_id.clone());
                }
            }
            None => {
                changed.insert(u.unit_id.clone());
            }
        }
    }

    for prev_u in &prev.units {
        if !seen_prev.contains(prev_u.unit_id.as_str()) {
            changed.insert(prev_u.unit_id.clone());
        }
    }
    changed
}

fn compute_body_bounds(
    graphics: &[RenderedGraphic],
    pins: &[RenderedPin],
    placement: UnitPlacement,
) -> WorldRect {
    let mut rect: Option<WorldRect> = None;

    for g in graphics {
        match g {
            RenderedGraphic::Polyline { points, .. } => {
                for &pt in points {
                    match &mut rect {
                        Some(r) => r.expand_point(pt),
                        None => rect = Some(WorldRect::from_point(pt)),
                    }
                }
            }
            RenderedGraphic::Text { at, .. } => match &mut rect {
                Some(r) => r.expand_point(*at),
                None => rect = Some(WorldRect::from_point(*at)),
            },
        }
    }

    if rect.is_none() {
        // Body-less units (e.g., TL074 Unit 5 power section): bound the inner pin body points.
        for pin in pins {
            if !pin.hide {
                match &mut rect {
                    Some(r) => r.expand_point(pin.body_point),
                    None => rect = Some(WorldRect::from_point(pin.body_point)),
                }
            }
        }
    }

    rect.unwrap_or_else(|| {
        WorldRect::new(
            placement.x - 1.27,
            placement.y - 1.27,
            placement.x + 1.27,
            placement.y + 1.27,
        )
    })
}

fn point_to_segment_distance(pt: WorldPoint, a: WorldPoint, b: WorldPoint) -> f64 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len_sq = vx * vx + vy * vy;
    if len_sq < 1e-12 {
        return pt.distance_to(a);
    }
    let t = (((pt.x - a.x) * vx + (pt.y - a.y) * vy) / len_sq).clamp(0.0, 1.0);
    let proj = WorldPoint::new(a.x + t * vx, a.y + t * vy);
    pt.distance_to(proj)
}

#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn append_symbol_graphics(
    src: &[SymbolGraphic],
    placement: UnitPlacement,
    out: &mut Vec<RenderedGraphic>,
) {
    for g in src {
        match g {
            SymbolGraphic::Polyline {
                points,
                stroke,
                fill,
            } => {
                if points.len() < 2 {
                    continue;
                }
                let transformed: Vec<WorldPoint> = points
                    .iter()
                    .map(|&p| transform_local_point(p, placement))
                    .collect();
                let closed = points.len() >= 3
                    && points
                        .first()
                        .zip(points.last())
                        .is_some_and(|(a, b)| (a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6);
                out.push(RenderedGraphic::Polyline {
                    points: transformed,
                    closed,
                    stroke_width_mm: effective_stroke_width(stroke.width),
                    fill: *fill,
                });
            }
            SymbolGraphic::Rectangle {
                start,
                end,
                stroke,
                fill,
            } => {
                let corners = [
                    *start,
                    Point {
                        x: end.x,
                        y: start.y,
                    },
                    *end,
                    Point {
                        x: start.x,
                        y: end.y,
                    },
                    *start,
                ];
                let transformed = corners
                    .into_iter()
                    .map(|p| transform_local_point(p, placement))
                    .collect();
                out.push(RenderedGraphic::Polyline {
                    points: transformed,
                    closed: true,
                    stroke_width_mm: effective_stroke_width(stroke.width),
                    fill: *fill,
                });
            }
            SymbolGraphic::Circle {
                center,
                radius,
                stroke,
                fill,
            } => {
                let pts = tessellate_circle_local(*center, *radius, 28)
                    .into_iter()
                    .map(|p| transform_local_point(p, placement))
                    .collect();
                out.push(RenderedGraphic::Polyline {
                    points: pts,
                    closed: true,
                    stroke_width_mm: effective_stroke_width(stroke.width),
                    fill: *fill,
                });
            }
            SymbolGraphic::Arc {
                start,
                mid,
                end,
                stroke,
                fill,
            } => {
                let pts = tessellate_arc_local(*start, *mid, *end, 20)
                    .into_iter()
                    .map(|p| transform_local_point(p, placement))
                    .collect();
                out.push(RenderedGraphic::Polyline {
                    points: pts,
                    closed: false,
                    stroke_width_mm: effective_stroke_width(stroke.width),
                    fill: *fill,
                });
            }
            SymbolGraphic::Bezier {
                points,
                stroke,
                fill,
            } => {
                if points.len() < 2 {
                    continue;
                }
                let pts = tessellate_bezier_local(points, 20)
                    .into_iter()
                    .map(|p| transform_local_point(p, placement))
                    .collect();
                out.push(RenderedGraphic::Polyline {
                    points: pts,
                    closed: false,
                    stroke_width_mm: effective_stroke_width(stroke.width),
                    fill: *fill,
                });
            }
            SymbolGraphic::Text {
                text,
                at,
                font_size,
                ..
            } => {
                if !text.is_empty() {
                    out.push(RenderedGraphic::Text {
                        text: text.clone(),
                        at: transform_local_point(*at, placement),
                        font_height_mm: font_size.1.max(0.8),
                    });
                }
            }
        }
    }
}

fn build_rendered_pins<'a>(
    sym_def: &SymbolDefinition,
    sym_pins: impl IntoIterator<Item = &'a SymbolPin>,
    circuit_pins: &[netloom_core::model::Pin],
    placement: UnitPlacement,
    power_rails: &HashMap<&str, PowerSymbolKind>,
    no_connect_count: &mut usize,
    power_rail_pin_count: &mut usize,
) -> Vec<RenderedPin> {
    let circuit_pin_map: HashMap<&str, &netloom_core::model::Pin> = circuit_pins
        .iter()
        .map(|p| (p.number.as_str(), p))
        .collect();

    let name_offset_mm = sym_def.pin_names_offset.unwrap_or(0.508).max(0.25);

    sym_pins
        .into_iter()
        .map(|sp| {
            let tp = transform_pin(sp, placement);
            let state = circuit_pin_map
                .get(sp.number.as_str())
                .map_or(PinState::Floating, |cp| cp.state.clone());

            if matches!(state, PinState::NoConnect) {
                *no_connect_count += 1;
            }

            let power_rail = match &state {
                PinState::Connected { net } => power_rails.get(net.as_str()).map(|&kind| {
                    *power_rail_pin_count += 1;
                    (net.clone(), kind)
                }),
                _ => None,
            };

            let display_name = if sp.name == "~" {
                String::new()
            } else {
                sp.name.clone()
            };

            RenderedPin {
                number: sp.number.clone(),
                name: display_name,
                graphic_style: sp.graphic_style.0.clone(),
                connection_point: tp.connection_point,
                body_point: tp.body_point,
                inward_dir: tp.inward_dir,
                outward_dir: tp.outward_dir,
                state,
                power_rail,
                hide: sp.hide,
                hide_number: sym_def.pin_numbers_hide,
                hide_name: sym_def.pin_names_hide,
                name_offset_mm,
            }
        })
        .collect()
}

fn effective_stroke_width(width: f64) -> f64 {
    if width <= 0.0 { 0.254 } else { width }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netloom_core::model::{Block, Component, Pin, PinElectricalType, Sourcing, Unit};
    use netloom_core::symbol::Stroke;

    fn make_rendered_pin(
        number: &str,
        connection_point: WorldPoint,
        body_point: WorldPoint,
        outward_dir: (f64, f64),
        power_rail: Option<(&str, PowerSymbolKind)>,
        hide: bool,
    ) -> RenderedPin {
        RenderedPin {
            number: number.to_owned(),
            name: number.to_owned(),
            graphic_style: "line".to_owned(),
            connection_point,
            body_point,
            inward_dir: (-outward_dir.0, -outward_dir.1),
            outward_dir,
            state: match power_rail {
                Some((net, _)) => PinState::Connected {
                    net: net.to_owned(),
                },
                None => PinState::Floating,
            },
            power_rail: power_rail.map(|(net, kind)| (net.to_owned(), kind)),
            hide,
            hide_number: false,
            hide_name: false,
            name_offset_mm: 0.508,
        }
    }

    fn make_unit_scene(
        unit_id: &str,
        component_id: &str,
        bounds: WorldRect,
        body_bounds: WorldRect,
        placement: UnitPlacement,
        pins: Vec<RenderedPin>,
    ) -> UnitScene {
        UnitScene {
            unit_id: unit_id.to_owned(),
            component_id: component_id.to_owned(),
            refdes: "U1".to_owned(),
            display_refdes: "U1".to_owned(),
            value: "TEST".to_owned(),
            block_name: None,
            assembly_bucket: AssemblyBucket::BasicSmd,
            placement,
            bounds,
            body_bounds,
            graphics: Vec::new(),
            pins,
            missing_symbol: false,
        }
    }

    #[test]
    fn power_symbol_kind_classifies_all_rail_names() {
        assert_eq!(
            PowerSymbolKind::from_net_name("GND"),
            PowerSymbolKind::Ground
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("0V"),
            PowerSymbolKind::Ground
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("VSS"),
            PowerSymbolKind::Ground
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("AGND"),
            PowerSymbolKind::Ground
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("dgnd"),
            PowerSymbolKind::Ground
        );

        assert_eq!(
            PowerSymbolKind::from_net_name("-12V"),
            PowerSymbolKind::NegativeSupply
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("VEE"),
            PowerSymbolKind::NegativeSupply
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("NEG_5V"),
            PowerSymbolKind::NegativeSupply
        );

        assert_eq!(
            PowerSymbolKind::from_net_name("+5V"),
            PowerSymbolKind::PositiveSupply
        );
        assert_eq!(
            PowerSymbolKind::from_net_name("VCC"),
            PowerSymbolKind::PositiveSupply
        );
    }

    #[test]
    fn build_empty_circuit_uses_default_world_bounds() {
        let circuit = Circuit::new("empty");
        let symbols = SymbolLibrary::default();
        let layout = SheetLayout::default();

        let scene = SceneCache::build(&circuit, &symbols, &layout, 1);
        assert_eq!(scene.world_bounds, WorldRect::new(-50.0, -40.0, 50.0, 40.0));
        assert_eq!(scene.units, Vec::new());
        assert_eq!(scene.blocks, Vec::new());
    }

    #[test]
    fn build_handles_display_refdes_block_counts_and_rect_query() {
        let mut circuit = Circuit::new("demo");
        circuit
            .blocks
            .push(Block::new("analog", None, Some("Analog stage")));

        let r1_unit = Unit::new(
            1,
            Some("A"),
            None,
            vec![Pin {
                number: "1".to_owned(),
                name: String::new(),
                electrical_type: PinElectricalType::Passive,
                state: PinState::Floating,
            }],
        );
        let r1_unit_id = r1_unit.id.clone();
        let r1 = Component {
            id: "cmp_r1".to_owned(),
            refdes: "R1".to_owned(),
            symbol_id: "Device:R".to_owned(),
            value: "10k".to_owned(),
            footprint: None,
            assembly_bucket: AssemblyBucket::BasicSmd,
            sourcing: Sourcing::default(),
            units: vec![r1_unit],
        };

        let first_unit = Unit::new(1, Some("A"), Some("analog"), Vec::new());
        let second_unit = Unit::new(2, Some(""), Some("analog"), Vec::new());
        let first_unit_id = first_unit.id.clone();
        let second_unit_id = second_unit.id.clone();
        let u1 = Component {
            id: "cmp_u1".to_owned(),
            refdes: "U1".to_owned(),
            symbol_id: "Amplifier_Operational:TL074".to_owned(),
            value: "TL074".to_owned(),
            footprint: None,
            assembly_bucket: AssemblyBucket::BasicSmd,
            sourcing: Sourcing::default(),
            units: vec![first_unit, second_unit],
        };

        circuit.components.push(r1);
        circuit.components.push(u1);

        let mut layout = SheetLayout::default();
        layout.units.insert(
            r1_unit_id.clone(),
            UnitPlacement {
                x: 0.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
        layout.units.insert(
            first_unit_id.clone(),
            UnitPlacement {
                x: 40.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
        layout.units.insert(
            second_unit_id.clone(),
            UnitPlacement {
                x: 80.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );

        let scene = SceneCache::build(&circuit, &SymbolLibrary::default(), &layout, 1);

        let r1_scene = &scene.units[scene.unit_index[&r1_unit_id]];
        assert_eq!(r1_scene.display_refdes, "R1");

        let first_scene = &scene.units[scene.unit_index[&first_unit_id]];
        assert_eq!(first_scene.display_refdes, "U1A");

        let second_scene = &scene.units[scene.unit_index[&second_unit_id]];
        assert_eq!(second_scene.display_refdes, "U1.2");

        assert_eq!(scene.blocks.len(), 1);
        assert_eq!(scene.blocks[0].unit_count, 2);

        let hits = scene.units_with_components_in_rect(WorldRect::new(-5.0, -5.0, 5.0, 5.0));
        assert_eq!(hits, vec![(r1_unit_id, "cmp_r1".to_owned())]);
        assert_eq!(
            scene.units_with_components_in_rect(WorldRect::new(200.0, 200.0, 210.0, 210.0)),
            Vec::new()
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn hit_test_pin_covers_power_rail_stubs_and_tie_breaking() {
        let placement = UnitPlacement {
            x: 0.0,
            y: 0.0,
            rotation_deg: 0,
            mirror_x: false,
            mirror_y: false,
        };

        // Unit 1: horizontal power-rail stub extending +4 mm in +X from (20, 10) to (24, 10).
        let horiz_unit = make_unit_scene(
            "unt_h",
            "cmp_h",
            WorldRect::new(15.0, 5.0, 20.0, 15.0),
            WorldRect::new(15.0, 5.0, 20.0, 15.0),
            placement,
            vec![make_rendered_pin(
                "1",
                WorldPoint::new(20.0, 10.0),
                WorldPoint::new(18.0, 10.0),
                (1.0, 0.0),
                Some(("+5V", PowerSymbolKind::PositiveSupply)),
                false,
            )],
        );

        // Unit 2: vertical power-rail stub extending +4 mm in +Y from (10, 20) to (10, 24).
        let vert_unit = make_unit_scene(
            "unt_v",
            "cmp_v",
            WorldRect::new(5.0, 15.0, 15.0, 20.0),
            WorldRect::new(5.0, 15.0, 15.0, 20.0),
            placement,
            vec![make_rendered_pin(
                "2",
                WorldPoint::new(10.0, 20.0),
                WorldPoint::new(10.0, 18.0),
                (0.0, 1.0),
                Some(("GND", PowerSymbolKind::Ground)),
                false,
            )],
        );

        // Unit 3: two pins at (0, 0) and (2, 0) to verify strict `<` tie-breaking.
        let tie_unit = make_unit_scene(
            "unt_t",
            "cmp_t",
            WorldRect::new(-1.0, -1.0, 3.0, 1.0),
            WorldRect::new(-1.0, -1.0, 3.0, 1.0),
            placement,
            vec![
                make_rendered_pin(
                    "1",
                    WorldPoint::new(0.0, 0.0),
                    WorldPoint::new(0.0, 0.0),
                    (-1.0, 0.0),
                    None,
                    false,
                ),
                make_rendered_pin(
                    "2",
                    WorldPoint::new(2.0, 0.0),
                    WorldPoint::new(2.0, 0.0),
                    (1.0, 0.0),
                    None,
                    false,
                ),
            ],
        );

        let units = vec![horiz_unit, vert_unit, tie_unit];
        let unit_index: HashMap<String, usize> = units
            .iter()
            .enumerate()
            .map(|(i, u)| (u.unit_id.clone(), i))
            .collect();
        let scene = SceneCache {
            layout_version: 1,
            units,
            unit_index,
            blocks: Vec::new(),
            world_bounds: WorldRect::new(-10.0, -10.0, 40.0, 40.0),
            routes: RouteCache::default(),
            no_connect_count: 0,
            power_rail_pin_count: 2,
        };

        // Horizontal stub: hit at x=23.5 with tolerance 0.5 (tests bounds padding +5.0 vs *5.0 too),
        // miss past stub end at x=25.0.
        let hit_h = scene
            .hit_test_pin(WorldPoint::new(23.5, 10.0), 0.5)
            .expect("should hit horizontal power-rail stub");
        assert_eq!(hit_h.unit_id, "unt_h");
        assert!(
            scene
                .hit_test_pin(WorldPoint::new(25.0, 10.0), 0.5)
                .is_none()
        );

        // Vertical stub: hit at y=23.5, miss past stub end at y=25.0.
        let hit_v = scene
            .hit_test_pin(WorldPoint::new(10.0, 23.5), 0.5)
            .expect("should hit vertical power-rail stub");
        assert_eq!(hit_v.unit_id, "unt_v");
        assert!(
            scene
                .hit_test_pin(WorldPoint::new(10.0, 25.0), 0.5)
                .is_none()
        );

        // Closer second pin wins (`dist < *bd`).
        let hit_closer = scene
            .hit_test_pin(WorldPoint::new(1.6, 0.0), 2.0)
            .expect("should hit closer pin 2");
        assert_eq!(hit_closer.pin_number, "2");

        // Exact equidistant midpoint keeps the first pin (`<`, not `<=`).
        let hit_tie = scene
            .hit_test_pin(WorldPoint::new(1.0, 0.0), 2.0)
            .expect("should hit pin 1 on tie");
        assert_eq!(hit_tie.pin_number, "1");
    }

    #[test]
    fn diff_changed_units_detects_pins_only_and_body_bounds_only_edits() {
        let placement = UnitPlacement {
            x: 10.0,
            y: 10.0,
            rotation_deg: 0,
            mirror_x: false,
            mirror_y: false,
        };
        let bounds = WorldRect::new(5.0, 5.0, 15.0, 15.0);
        let u1 = make_unit_scene("unt_1", "cmp_1", bounds, bounds, placement, Vec::new());
        let u2 = make_unit_scene("unt_2", "cmp_2", bounds, bounds, placement, Vec::new());
        let u3 = make_unit_scene("unt_3", "cmp_3", bounds, bounds, placement, Vec::new());

        let prev = SceneCache {
            layout_version: 1,
            unit_index: HashMap::from([
                ("unt_1".to_owned(), 0),
                ("unt_2".to_owned(), 1),
                ("unt_3".to_owned(), 2),
            ]),
            units: vec![u1.clone(), u2.clone(), u3.clone()],
            blocks: Vec::new(),
            world_bounds: bounds,
            routes: RouteCache::default(),
            no_connect_count: 0,
            power_rail_pin_count: 0,
        };

        // u1: only pins changed; u2: only body_bounds changed; u3: unchanged.
        let mut u1_next = u1;
        u1_next.pins.push(make_rendered_pin(
            "1",
            WorldPoint::new(15.0, 10.0),
            WorldPoint::new(12.0, 10.0),
            (1.0, 0.0),
            None,
            false,
        ));
        let mut u2_next = u2;
        u2_next.body_bounds = WorldRect::new(4.0, 4.0, 16.0, 16.0);

        let changed = diff_changed_units(&prev, &[u1_next, u2_next, u3]);
        assert!(changed.contains("unt_1"));
        assert!(changed.contains("unt_2"));
        assert!(!changed.contains("unt_3"));
    }

    #[test]
    fn compute_body_bounds_respects_pin_visibility_and_fallback_box() {
        let placement = UnitPlacement {
            x: 10.0,
            y: 20.0,
            rotation_deg: 0,
            mirror_x: false,
            mirror_y: false,
        };

        let visible_pin = make_rendered_pin(
            "1",
            WorldPoint::new(0.0, 0.0),
            WorldPoint::new(3.0, 4.0),
            (1.0, 0.0),
            None,
            false,
        );
        let hidden_pin = make_rendered_pin(
            "2",
            WorldPoint::new(0.0, 0.0),
            WorldPoint::new(99.0, 99.0),
            (1.0, 0.0),
            None,
            true,
        );

        let from_pins = compute_body_bounds(&[], &[visible_pin, hidden_pin.clone()], placement);
        assert_eq!(from_pins, WorldRect::new(3.0, 4.0, 3.0, 4.0));

        let fallback = compute_body_bounds(&[], &[hidden_pin], placement);
        assert!((fallback.min_x - 8.73).abs() < 1e-9);
        assert!((fallback.min_y - 18.73).abs() < 1e-9);
        assert!((fallback.max_x - 11.27).abs() < 1e-9);
        assert!((fallback.max_y - 21.27).abs() < 1e-9);
    }

    #[test]
    fn point_to_segment_distance_covers_degenerate_interior_and_endpoints() {
        // Degenerate zero-length segment.
        let deg = point_to_segment_distance(
            WorldPoint::new(5.0, 7.0),
            WorldPoint::new(2.0, 3.0),
            WorldPoint::new(2.0, 3.0),
        );
        assert!((deg - 5.0).abs() < 1e-9);

        // Diagonal segment (2, 3) -> (5, 7) with vx=3, vy=4, len=5.
        let a = WorldPoint::new(2.0, 3.0);
        let b = WorldPoint::new(5.0, 7.0);

        // Exact midpoint (t = 0.5).
        assert!(point_to_segment_distance(WorldPoint::new(3.5, 5.0), a, b).abs() < 1e-9);

        // Perpendicular offset of 1.0 at t = 0.5 (unit normal = (-0.8, 0.6)).
        let d_mid = point_to_segment_distance(WorldPoint::new(2.7, 5.6), a, b);
        assert!((d_mid - 1.0).abs() < 1e-9, "d_mid={d_mid}");

        // Perpendicular offset of 2.0 at t = 0.3 -> proj = (2.9, 4.2), pt = (1.3, 5.4).
        let d_t03 = point_to_segment_distance(WorldPoint::new(1.3, 5.4), a, b);
        assert!((d_t03 - 2.0).abs() < 1e-9, "d_t03={d_t03}");

        // Clamped before `a`.
        let d_before = point_to_segment_distance(WorldPoint::new(1.0, 1.0), a, b);
        assert!((d_before - 5.0_f64.sqrt()).abs() < 1e-9);

        // Clamped past `b`.
        let d_after = point_to_segment_distance(WorldPoint::new(8.0, 11.0), a, b);
        assert!((d_after - 5.0).abs() < 1e-9);

        // Exact len_sq == 1e-12 boundary uses the projection path (`<`, not `<=`).
        let mut vx = 1e-12_f64.sqrt();
        if vx * vx > 1e-12 {
            vx = f64::from_bits(vx.to_bits() - 1);
        }
        let vy = (1e-12 - vx * vx).sqrt();
        assert_eq!(vx * vx + vy * vy, 1e-12);
        let eps_a = WorldPoint::new(0.0, 0.0);
        let eps_b = WorldPoint::new(vx, vy);
        let d_at_b = point_to_segment_distance(eps_b, eps_a, eps_b);
        assert!(d_at_b < 1e-9, "expected ~0.0 at endpoint b, got {d_at_b}");
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn append_symbol_graphics_covers_polyline_closure_and_bezier_thresholds() {
        let placement = UnitPlacement {
            x: 0.0,
            y: 0.0,
            rotation_deg: 0,
            mirror_x: false,
            mirror_y: false,
        };
        let stroke = Stroke {
            width: 0.0,
            stroke_type: "default".to_owned(),
        };

        let src = vec![
            // 1-point polyline: skipped.
            SymbolGraphic::Polyline {
                points: vec![Point { x: 1.0, y: 1.0 }],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // 2-point polyline with identical endpoints: emitted, closed == false (needs >= 3).
            SymbolGraphic::Polyline {
                points: vec![Point { x: 2.0, y: 3.0 }, Point { x: 2.0, y: 3.0 }],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // 4-point closed triangle at non-zero coordinates: closed == true.
            SymbolGraphic::Polyline {
                points: vec![
                    Point { x: 2.0, y: 3.0 },
                    Point { x: 5.0, y: 3.0 },
                    Point { x: 3.5, y: 6.0 },
                    Point { x: 2.0, y: 3.0 },
                ],
                stroke: stroke.clone(),
                fill: FillType::Outline,
            },
            // 3-point open polyline where only X matches: closed == false.
            SymbolGraphic::Polyline {
                points: vec![
                    Point { x: 2.0, y: 3.0 },
                    Point { x: 5.0, y: 3.0 },
                    Point { x: 2.0, y: 6.0 },
                ],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // 3-point open polyline where only Y matches: closed == false.
            SymbolGraphic::Polyline {
                points: vec![
                    Point { x: 2.0, y: 3.0 },
                    Point { x: 5.0, y: 6.0 },
                    Point { x: 4.0, y: 3.0 },
                ],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // Exact 1e-6 delta in X: closed == false (strict `< 1e-6`).
            SymbolGraphic::Polyline {
                points: vec![
                    Point { x: 0.0, y: 0.0 },
                    Point { x: 1.0, y: 1.0 },
                    Point { x: 1e-6, y: 0.0 },
                ],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // Exact 1e-6 delta in Y: closed == false (strict `< 1e-6`).
            SymbolGraphic::Polyline {
                points: vec![
                    Point { x: 0.0, y: 0.0 },
                    Point { x: 1.0, y: 1.0 },
                    Point { x: 0.0, y: 1e-6 },
                ],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // 0-point bezier: skipped.
            SymbolGraphic::Bezier {
                points: vec![],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // 1-point bezier: skipped.
            SymbolGraphic::Bezier {
                points: vec![Point { x: 0.0, y: 0.0 }],
                stroke: stroke.clone(),
                fill: FillType::None,
            },
            // 2-point bezier: emitted.
            SymbolGraphic::Bezier {
                points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 2.0, y: 2.0 }],
                stroke,
                fill: FillType::None,
            },
        ];

        let mut out = Vec::new();
        append_symbol_graphics(&src, placement, &mut out);
        assert_eq!(out.len(), 7);
        match out.last().expect("emitted 2-point bezier") {
            RenderedGraphic::Polyline { points, .. } => {
                assert!(points.len() >= 2);
                let last = points.last().expect("bezier end");
                assert!((last.x - 2.0).abs() < 1e-6 && (last.y + 2.0).abs() < 1e-6);
            }
            RenderedGraphic::Text { .. } => panic!("expected polyline for bezier"),
        }

        let closed_flags: Vec<bool> = out
            .iter()
            .map(|g| match g {
                RenderedGraphic::Polyline { closed, .. } => *closed,
                RenderedGraphic::Text { .. } => panic!("unexpected text"),
            })
            .collect();
        assert_eq!(
            closed_flags,
            vec![false, true, false, false, false, false, false]
        );
    }

    #[test]
    fn effective_stroke_width_defaults_non_positive_values() {
        assert!((effective_stroke_width(0.0) - 0.254).abs() < 1e-9);
        assert!((effective_stroke_width(-0.5) - 0.254).abs() < 1e-9);
        assert!((effective_stroke_width(0.4) - 0.4).abs() < 1e-9);
    }

    #[test]
    fn scene_build_excludes_unit_straddling_grid_limit_from_world_and_block_bounds() {
        let mut circuit = Circuit::new("grid_limit");
        circuit.components.push(Component {
            id: "cmp_edge".into(),
            refdes: "U1".into(),
            value: "EDGE".into(),
            symbol_id: "Missing:Part".into(),
            footprint: None,
            assembly_bucket: AssemblyBucket::BasicSmd,
            sourcing: Sourcing::default(),
            units: vec![Unit {
                id: "unt_edge".into(),
                unit_number: 1,
                name: Some("A".into()),
                block: Some("EDGE_BLK".into()),
                pins: Vec::new(),
            }],
        });

        // Place right at MAX_GRID_COORD * ROUTE_GRID_MM so fallback box min_x is in-range
        // while max_x (+3.81 mm) exceeds MAX_GRID_COORD.
        let edge_x = f64::from(crate::router::MAX_GRID_COORD) * crate::router::ROUTE_GRID_MM;
        let mut layout = SheetLayout::default();
        layout.units.insert(
            "unt_edge".into(),
            UnitPlacement {
                x: edge_x,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );

        let scene = SceneCache::build(&circuit, &SymbolLibrary::default(), &layout, 1);
        assert!(
            !scene.blocks.iter().any(|b| b.name == "EDGE_BLK"),
            "out-of-range unit must not poison block_bounds"
        );
        // When no in-range units exist, world_bounds falls back to the default origin box.
        assert!(scene.world_bounds.max_x < 1000.0);
    }
}
