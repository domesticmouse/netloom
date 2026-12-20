//! Cached obstacle-avoiding orthogonal A* wire router with strict no-overlap
//! guarantees and incremental invalidation on Unit move or rotate.
//!
//! Every routed wire consists strictly of horizontal and vertical [`WireSegment`]s
//! aligned to [`ROUTE_GRID_MM`] (`1.27` mm / 50 mil KiCad grid) so the canvas can
//! paint them via `window.paint_quad` at 120 FPS with zero path tessellation cost.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};

use netloom_core::model::PinState;
use thiserror::Error;

use crate::geometry::{SCHEMATIC_GRID_MM, WorldPoint, WorldRect};
use crate::scene::UnitScene;

/// Routing grid pitch in millimeters (matches KiCad 50 mil = `1.27` mm schematic grid).
pub const ROUTE_GRID_MM: f64 = SCHEMATIC_GRID_MM;
/// Maximum accepted absolute grid coordinate (`±1_000_000` cells ≈ ±1.27 km world space).
pub const MAX_GRID_COORD: i32 = 1_000_000;
/// Maximum Manhattan cell span for cell-by-cell `GridEdge` fallback expansion (~5.2 m).
pub const MAX_FALLBACK_MANHATTAN_CELLS: u64 = 4_096;
/// Maximum obstacle body rasterization area per Unit in grid cells (~635 mm × 635 mm).
const MAX_OBSTACLE_BODY_CELLS: u64 = 250_000;

/// Error returned when converting a world-space point into a bounded [`GridPoint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum GridCoordError {
    /// One or both world coordinates were `NaN` or `±Inf`.
    #[error("world coordinate must be finite")]
    NonFinite,
    /// Rounded grid coordinate exceeded `[-MAX_GRID_COORD, MAX_GRID_COORD]`.
    #[error("world coordinate exceeds routing grid limit (±{MAX_GRID_COORD} cells)")]
    OutOfRange,
}

/// Cost of stepping 1 grid cell along an unoccupied edge.
const STEP_COST: u32 = 10;
/// Cost of stepping 1 grid cell along an edge already owned by the same Net (encourages clean trunks).
const SAME_NET_STEP_COST: u32 = 2;
/// Extra cost for making a 90-degree bend (minimizes staircases and zig-zags).
const BEND_PENALTY: u32 = 16;
/// Extra cost for crossing another Net perpendicularly (avoids crossings when a detour exists).
const CROSSING_PENALTY: u32 = 35;
/// Maximum A* node expansions per two-pin route before falling back to a wider/relaxed pass.
const MAX_ASTAR_EXPANSIONS: usize = 60_000;
/// Tight search-window padding in grid cells around the two endpoints.
const TIGHT_WINDOW_MARGIN_CELLS: i32 = 22;
/// Expanded search-window padding in grid cells around the whole schematic when tight search fails.
const WIDE_WINDOW_MARGIN_CELLS: i32 = 16;

/// Discrete integer coordinate on the [`ROUTE_GRID_MM`] orthogonal routing grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GridPoint {
    /// Grid X index (`world_x / ROUTE_GRID_MM`).
    pub x: i32,
    /// Grid Y index (`world_y / ROUTE_GRID_MM`).
    pub y: i32,
}

impl GridPoint {
    /// Creates a new grid coordinate.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Converts a world-space point (mm) to the nearest bounded routing grid cell.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "grid/pixel coordinate values are bounded within target integer range"
    )]
    pub fn try_from_world(pt: WorldPoint) -> Result<Self, GridCoordError> {
        if !pt.is_finite() {
            return Err(GridCoordError::NonFinite);
        }
        let gx = (pt.x / ROUTE_GRID_MM).round();
        let gy = (pt.y / ROUTE_GRID_MM).round();
        let max = f64::from(MAX_GRID_COORD);
        if !gx.is_finite() || !gy.is_finite() || gx.abs() > max || gy.abs() > max {
            return Err(GridCoordError::OutOfRange);
        }
        Ok(Self {
            x: gx as i32,
            y: gy as i32,
        })
    }

    /// Converts this grid cell back to world-space millimeters.
    pub fn to_world(self) -> WorldPoint {
        WorldPoint::new(
            f64::from(self.x) * ROUTE_GRID_MM,
            f64::from(self.y) * ROUTE_GRID_MM,
        )
    }

    /// Manhattan distance in grid cells (saturating on `u32` overflow).
    pub const fn manhattan(self, other: Self) -> u32 {
        self.x
            .abs_diff(other.x)
            .saturating_add(self.y.abs_diff(other.y))
    }

    const fn manhattan_u64(self, other: Self) -> u64 {
        (self.x.abs_diff(other.x) as u64) + (self.y.abs_diff(other.y) as u64)
    }

    const fn checked_step(self, dir: Dir) -> Option<Self> {
        match dir {
            Dir::Right => match self.x.checked_add(1) {
                Some(x) => Some(Self::new(x, self.y)),
                None => None,
            },
            Dir::Left => match self.x.checked_sub(1) {
                Some(x) => Some(Self::new(x, self.y)),
                None => None,
            },
            Dir::Down => match self.y.checked_add(1) {
                Some(y) => Some(Self::new(self.x, y)),
                None => None,
            },
            Dir::Up => match self.y.checked_sub(1) {
                Some(y) => Some(Self::new(self.x, y)),
                None => None,
            },
        }
    }
}

/// Cardinal movement direction on the orthogonal routing grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
enum Dir {
    Right = 0,
    Left = 1,
    Down = 2,
    Up = 3,
}

impl Dir {
    const ALL: [Self; 4] = [Self::Right, Self::Left, Self::Down, Self::Up];

    const fn index(self) -> usize {
        self as usize
    }

    const fn is_horizontal(self) -> bool {
        matches!(self, Self::Right | Self::Left)
    }

    const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::Right,
            1 => Self::Left,
            2 => Self::Down,
            _ => Self::Up,
        }
    }

    fn from_outward_vec(v: (f64, f64)) -> Self {
        if v.0.abs() >= v.1.abs() {
            if v.0 >= 0.0 { Self::Right } else { Self::Left }
        } else if v.1 >= 0.0 {
            Self::Down
        } else {
            Self::Up
        }
    }
}

/// Canonical unit edge between two adjacent grid cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum GridEdge {
    /// Horizontal edge between `(x, y)` and `(x + 1, y)`.
    Horizontal { x: i32, y: i32 },
    /// Vertical edge between `(x, y)` and `(x, y + 1)`.
    Vertical { x: i32, y: i32 },
}

impl GridEdge {
    fn between(a: GridPoint, b: GridPoint) -> Option<Self> {
        if a.y == b.y && a.x.abs_diff(b.x) == 1 {
            Some(Self::Horizontal {
                x: a.x.min(b.x),
                y: a.y,
            })
        } else if a.x == b.x && a.y.abs_diff(b.y) == 1 {
            Some(Self::Vertical {
                x: a.x,
                y: a.y.min(b.y),
            })
        } else {
            None
        }
    }

    const fn endpoints(self) -> (GridPoint, GridPoint) {
        match self {
            Self::Horizontal { x, y } => {
                (GridPoint::new(x, y), GridPoint::new(x.saturating_add(1), y))
            }
            Self::Vertical { x, y } => {
                (GridPoint::new(x, y), GridPoint::new(x, y.saturating_add(1)))
            }
        }
    }
}

/// A strictly orthogonal (horizontal or vertical) wire segment in world space (mm).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WireSegment {
    /// Start point of the orthogonal segment.
    pub start: WorldPoint,
    /// End point of the orthogonal segment.
    pub end: WorldPoint,
}

impl WireSegment {
    /// Creates a new orthogonal wire segment.
    pub const fn new(start: WorldPoint, end: WorldPoint) -> Self {
        Self { start, end }
    }

    /// Returns `true` if this segment is horizontal (`start.y == end.y` within epsilon).
    pub fn is_horizontal(self) -> bool {
        (self.start.y - self.end.y).abs() < 1e-6
    }

    /// Returns `true` if this segment is vertical (`start.x == end.x` within epsilon).
    pub fn is_vertical(self) -> bool {
        (self.start.x - self.end.x).abs() < 1e-6
    }

    /// Returns `true` if this segment is strictly horizontal or vertical.
    pub fn is_orthogonal(self) -> bool {
        self.is_horizontal() || self.is_vertical()
    }

    /// Returns the axis-aligned bounding box of this segment.
    pub const fn bounds(self) -> WorldRect {
        WorldRect::from_corners(self.start, self.end)
    }

    /// Euclidean distance from `pt` to this orthogonal segment.
    pub fn distance_to_point(self, pt: WorldPoint) -> f64 {
        let min_x = self.start.x.min(self.end.x);
        let max_x = self.start.x.max(self.end.x);
        let min_y = self.start.y.min(self.end.y);
        let max_y = self.start.y.max(self.end.y);
        let clamped_x = pt.x.clamp(min_x, max_x);
        let clamped_y = pt.y.clamp(min_y, max_y);
        pt.distance_to(WorldPoint::new(clamped_x, clamped_y))
    }

    /// Returns `true` if this orthogonal segment intersects `rect` (inclusive of boundaries).
    pub fn intersects_rect(self, rect: WorldRect) -> bool {
        let seg_rect = self.bounds();
        seg_rect.intersects(rect)
    }

    /// Returns `true` if the open/closed interior of this segment passes strictly inside `rect`
    /// (useful for verifying zero body overlaps).
    pub fn intersects_rect_strict_interior(self, rect: WorldRect, eps: f64) -> bool {
        let min_x = self.start.x.min(self.end.x);
        let max_x = self.start.x.max(self.end.x);
        let min_y = self.start.y.min(self.end.y);
        let max_y = self.start.y.max(self.end.y);
        max_x > rect.min_x + eps
            && min_x < rect.max_x - eps
            && max_y > rect.min_y + eps
            && min_y < rect.max_y - eps
    }
}

/// Identifies a specific Pin endpoint belonging to a routed Net.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedPinEndpoint {
    /// Owning `Unit::id`.
    pub unit_id: String,
    /// Pin number string (e.g., `"1"`, `"3"`).
    pub pin_number: String,
    /// World-space outer connection point.
    pub connection_point: WorldPoint,
    /// Outward unit direction vector away from the symbol body.
    pub outward_dir: (f64, f64),
    /// Discrete routing grid coordinate for this pin tip.
    pub grid: GridPoint,
}

/// Reason why a Net was skipped or degraded during orthogonal routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingSkipReason {
    /// At least one Pin on the Net had a `NaN` or `±Inf` coordinate.
    NonFiniteCoordinate,
    /// At least one Pin on the Net exceeded `±MAX_GRID_COORD`.
    CoordinateOutOfRange,
    /// At least one MST pair fell back to O(1) 2-segment geometry above `MAX_FALLBACK_MANHATTAN_CELLS`.
    FallbackDegraded,
}

/// Per-Net diagnostic recorded when a Net is skipped or degraded during routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingDiagnostic {
    /// Name of the affected Net.
    pub net_name: String,
    /// Classification of the skip or degradation.
    pub reason: RoutingSkipReason,
    /// Human-readable diagnostic detail.
    pub detail: String,
}

/// Cached orthogonal routing result for one signal Net.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedNet {
    /// Net name from `Circuit::nets`.
    pub net_name: String,
    /// Simplified maximal orthogonal wire segments (strictly horizontal or vertical).
    pub segments: Vec<WireSegment>,
    /// World-space junction dots where 3+ segments (or a pin + passing wire) meet.
    pub junctions: Vec<WorldPoint>,
    /// Axis-aligned bounding box of all segments in this Net.
    pub bounds: WorldRect,
    /// Pin endpoints connected by this Net.
    pub endpoints: Vec<RoutedPinEndpoint>,
    /// `layout_version` at which this Net was last routed (used to verify incremental caching).
    pub route_version: u64,
    /// Non-fatal diagnostic carried on this Net if any pair degraded to O(1) 2-segment fallback.
    pub fallback_diagnostic: Option<RoutingDiagnostic>,
    /// Unit grid edges owned by this Net (retained for O(1) incremental obstacle rebuilding).
    grid_edges: Vec<GridEdge>,
}

/// Telemetry from the most recent routing or incremental update pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutingStats {
    /// Number of Nets preserved directly from the previous cache without re-routing.
    pub cache_hits: usize,
    /// Number of Nets freshly routed or invalidated and re-routed.
    pub cache_misses: usize,
    /// Sorted list of Net names that were re-routed in the last build/update.
    pub rerouted_nets: Vec<String>,
    /// Deterministic per-Net diagnostics (sorted by `net_name`) for skipped or degraded Nets.
    pub diagnostics: Vec<RoutingDiagnostic>,
}

/// Cached orthogonal routing state for all signal Nets in a schematic.
#[derive(Debug, Clone, Default)]
pub struct RouteCache {
    /// Routed signal Nets keyed by Net name in deterministic alphabetical order.
    pub nets: BTreeMap<String, RoutedNet>,
    /// Statistics from the most recent full build or incremental update.
    pub stats: RoutingStats,
}

impl RouteCache {
    /// Routes all multi-pin signal Nets in `units` from scratch at `layout_version`.
    pub fn build_all(units: &[UnitScene], world_bounds: WorldRect, layout_version: u64) -> Self {
        let (net_endpoints, mut diagnostics) = collect_signal_net_endpoints(units);
        let mut grid_map = ObstacleMap::from_units(units, world_bounds);
        let mut nets = BTreeMap::new();
        let mut rerouted_nets = Vec::new();

        for (net_name, endpoints) in net_endpoints {
            if endpoints.len() < 2 {
                continue;
            }
            let routed = route_single_net(&net_name, endpoints, &grid_map, layout_version);
            if let Some(diag) = routed.fallback_diagnostic.clone() {
                diagnostics.push(diag);
            }
            grid_map.register_routed_net(&routed);
            rerouted_nets.push(net_name.clone());
            nets.insert(net_name, routed);
        }

        diagnostics.sort_by(|a, b| a.net_name.cmp(&b.net_name));
        let cache_misses = rerouted_nets.len();
        Self {
            nets,
            stats: RoutingStats {
                cache_hits: 0,
                cache_misses,
                rerouted_nets,
                diagnostics,
            },
        }
    }

    /// Incrementally updates `prev` after a Sheet Layout change, preserving unaffected
    /// Net routes verbatim and re-routing only Nets attached to `changed_units` or
    /// newly intersected by a moved/rotated Unit's body or pins.
    pub fn update_incremental(
        prev: &Self,
        units: &[UnitScene],
        changed_units: &HashSet<String>,
        world_bounds: WorldRect,
        layout_version: u64,
    ) -> Self {
        let (net_endpoints, mut diagnostics) = collect_signal_net_endpoints(units);
        let mut grid_map = ObstacleMap::from_units(units, world_bounds);

        // Collect obstacle boxes and pin cells belonging to moved/rotated units so we can
        // invalidate any cached net that a moved unit was dropped onto.
        let changed_unit_scenes: Vec<&UnitScene> = units
            .iter()
            .filter(|u| changed_units.contains(&u.unit_id))
            .collect();

        let mut preserved: BTreeMap<String, RoutedNet> = BTreeMap::new();
        let mut to_reroute: Vec<(String, Vec<RoutedPinEndpoint>)> = Vec::new();

        for (net_name, endpoints) in net_endpoints {
            if endpoints.len() < 2 {
                continue;
            }

            let can_reuse = prev.nets.get(&net_name).is_some_and(|cached| {
                let endpoints_unchanged = cached.endpoints.len() == endpoints.len()
                    && cached.endpoints.iter().zip(endpoints.iter()).all(|(a, b)| {
                        a.unit_id == b.unit_id && a.pin_number == b.pin_number && a.grid == b.grid
                    });

                let touches_changed_unit = endpoints
                    .iter()
                    .any(|ep| changed_units.contains(&ep.unit_id));

                endpoints_unchanged
                    && !touches_changed_unit
                    && !net_collides_with_units(cached, &changed_unit_scenes)
            });

            if can_reuse {
                let cached = prev.nets[&net_name].clone();
                if let Some(diag) = cached.fallback_diagnostic.clone() {
                    diagnostics.push(diag);
                }
                grid_map.register_routed_net(&cached);
                preserved.insert(net_name, cached);
            } else {
                to_reroute.push((net_name, endpoints));
            }
        }

        let cache_hits = preserved.len();
        let mut rerouted_nets = Vec::with_capacity(to_reroute.len());

        for (net_name, endpoints) in to_reroute {
            let routed = route_single_net(&net_name, endpoints, &grid_map, layout_version);
            if let Some(diag) = routed.fallback_diagnostic.clone() {
                diagnostics.push(diag);
            }
            grid_map.register_routed_net(&routed);
            rerouted_nets.push(net_name.clone());
            preserved.insert(net_name, routed);
        }

        diagnostics.sort_by(|a, b| a.net_name.cmp(&b.net_name));
        let cache_misses = rerouted_nets.len();
        Self {
            nets: preserved,
            stats: RoutingStats {
                cache_hits,
                cache_misses,
                rerouted_nets,
                diagnostics,
            },
        }
    }

    /// Hit-tests `world_pt` against all routed Net wire segments within `tolerance_mm`,
    /// returning the closest matching Net name.
    pub fn hit_test_net(&self, world_pt: WorldPoint, tolerance_mm: f64) -> Option<&str> {
        let mut best: Option<(&str, f64)> = None;
        for (net_name, routed) in &self.nets {
            if !routed.bounds.padded(tolerance_mm).contains(world_pt) {
                continue;
            }
            for seg in &routed.segments {
                let dist = seg.distance_to_point(world_pt);
                if dist <= tolerance_mm && best.is_none_or(|(_, best_d)| dist < best_d) {
                    best = Some((net_name.as_str(), dist));
                }
            }
        }
        best.map(|(name, _)| name)
    }
}

/// Checks if any segment of `routed` collides with any Unit's body or unrelated pins.
fn net_collides_with_units(routed: &RoutedNet, units: &[&UnitScene]) -> bool {
    for unit in units {
        let body_padded = unit.body_bounds.padded(0.15);
        for seg in &routed.segments {
            if seg.intersects_rect(body_padded) {
                return true;
            }
        }
        for pin in &unit.pins {
            if pin.hide {
                continue;
            }
            let same_net = matches!(
                &pin.state,
                PinState::Connected { net } if net == &routed.net_name
            );
            if same_net {
                continue;
            }
            let stem_rect =
                WorldRect::from_corners(pin.connection_point, pin.body_point).padded(0.15);
            for seg in &routed.segments {
                if seg.intersects_rect(stem_rect) {
                    return true;
                }
            }
        }
    }
    false
}

/// Collects all visible non-power-rail Pin endpoints grouped by Net name.
///
/// Any Net with at least one Pin whose coordinates fail [`GridPoint::try_from_world`] is skipped
/// in full (whole-Net skip) and recorded in the returned diagnostics list (first invalid Pin in
/// `units` iteration order).
fn collect_signal_net_endpoints(
    units: &[UnitScene],
) -> (
    BTreeMap<String, Vec<RoutedPinEndpoint>>,
    Vec<RoutingDiagnostic>,
) {
    let mut map: BTreeMap<String, Vec<RoutedPinEndpoint>> = BTreeMap::new();
    let mut skipped: BTreeMap<String, RoutingDiagnostic> = BTreeMap::new();

    for unit in units {
        for pin in &unit.pins {
            if pin.hide || pin.power_rail.is_some() {
                continue;
            }
            if let PinState::Connected { ref net } = pin.state {
                if skipped.contains_key(net) {
                    continue;
                }
                match GridPoint::try_from_world(pin.connection_point) {
                    Ok(grid) => {
                        map.entry(net.clone()).or_default().push(RoutedPinEndpoint {
                            unit_id: unit.unit_id.clone(),
                            pin_number: pin.number.clone(),
                            connection_point: pin.connection_point,
                            outward_dir: pin.outward_dir,
                            grid,
                        });
                    }
                    Err(err) => {
                        map.remove(net);
                        let reason = match err {
                            GridCoordError::NonFinite => RoutingSkipReason::NonFiniteCoordinate,
                            GridCoordError::OutOfRange => RoutingSkipReason::CoordinateOutOfRange,
                        };
                        skipped.insert(
                            net.clone(),
                            RoutingDiagnostic {
                                net_name: net.clone(),
                                reason,
                                detail: format!(
                                    "unit '{}' pin '{}' at ({}, {}): {err}",
                                    unit.unit_id,
                                    pin.number,
                                    pin.connection_point.x,
                                    pin.connection_point.y
                                ),
                            },
                        );
                    }
                }
            }
        }
    }
    (map, skipped.into_values().collect())
}

/// Grid-level obstacle & wire-occupancy map enforcing strict no-overlap routing.
struct ObstacleMap {
    /// Grid cells blocked by symbol bodies and pin stems.
    blocked_cells: HashSet<GridPoint>,
    /// Pin tip cells mapped to the Net name attached to them (or `None` if floating/NC/power).
    pin_tips: HashMap<GridPoint, Option<String>>,
    /// Horizontal edges occupied by already-routed Nets.
    occ_h_edges: HashMap<(i32, i32), String>,
    /// Vertical edges occupied by already-routed Nets.
    occ_v_edges: HashMap<(i32, i32), String>,
    /// Cells touched by a horizontal wire of a given Net.
    cell_has_h: HashMap<GridPoint, String>,
    /// Cells touched by a vertical wire of a given Net.
    cell_has_v: HashMap<GridPoint, String>,
    /// Corner / bend / junction cells of already-routed Nets (foreign nets may not enter).
    occ_corners: HashMap<GridPoint, String>,
    /// Global routing grid bounds (with margin).
    global_min: GridPoint,
    global_max: GridPoint,
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "grid/pixel coordinate values are bounded within target integer range"
)]
fn bounded_grid_floor(mm: f64) -> Option<i32> {
    if !mm.is_finite() {
        return None;
    }
    let val = (mm / ROUTE_GRID_MM).floor();
    let max = f64::from(MAX_GRID_COORD);
    (val.is_finite() && val.abs() <= max).then_some(val as i32)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "grid/pixel coordinate values are bounded within target integer range"
)]
fn bounded_grid_ceil(mm: f64) -> Option<i32> {
    if !mm.is_finite() {
        return None;
    }
    let val = (mm / ROUTE_GRID_MM).ceil();
    let max = f64::from(MAX_GRID_COORD);
    (val.is_finite() && val.abs() <= max).then_some(val as i32)
}

impl ObstacleMap {
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn from_units(units: &[UnitScene], world_bounds: WorldRect) -> Self {
        let mut blocked_cells = HashSet::new();
        let mut pin_tips: HashMap<GridPoint, Option<String>> = HashMap::new();
        let mut valid_bounds: Option<(GridPoint, GridPoint)> = None;

        let mut expand_valid = |g: GridPoint| match &mut valid_bounds {
            Some((mn, mx)) => {
                mn.x = mn.x.min(g.x);
                mn.y = mn.y.min(g.y);
                mx.x = mx.x.max(g.x);
                mx.y = mx.y.max(g.y);
            }
            None => valid_bounds = Some((g, g)),
        };

        // First collect all valid pin tip grid cells so we never accidentally mark a pin tip
        // as an unconditional body cell.
        for unit in units {
            for pin in &unit.pins {
                if pin.hide {
                    continue;
                }
                let Ok(tip_grid) = GridPoint::try_from_world(pin.connection_point) else {
                    continue;
                };
                expand_valid(tip_grid);
                let net_opt = if pin.power_rail.is_some() {
                    None
                } else if let PinState::Connected { ref net } = pin.state {
                    Some(net.clone())
                } else {
                    None
                };
                pin_tips.insert(tip_grid, net_opt);
            }
        }

        // Mark valid symbol bodies and pin stems as blocked cells.
        for unit in units {
            let body = unit.body_bounds;
            if body.is_valid()
                && let (Some(x_min), Some(x_max), Some(y_min), Some(y_max)) = (
                    bounded_grid_floor(body.min_x - 0.1),
                    bounded_grid_ceil(body.max_x + 0.1),
                    bounded_grid_floor(body.min_y - 0.1),
                    bounded_grid_ceil(body.max_y + 0.1),
                )
                && x_min <= x_max
                && y_min <= y_max
            {
                let span_x = i64::from(x_max) - i64::from(x_min) + 1;
                let span_y = i64::from(y_max) - i64::from(y_min) + 1;
                let area = span_x.saturating_mul(span_y);
                if area >= 0 && area.cast_unsigned() <= MAX_OBSTACLE_BODY_CELLS {
                    expand_valid(GridPoint::new(x_min, y_min));
                    expand_valid(GridPoint::new(x_max, y_max));
                    for gx in x_min..=x_max {
                        for gy in y_min..=y_max {
                            let g = GridPoint::new(gx, gy);
                            let w = g.to_world();
                            if body.padded(0.1).contains(w) && !pin_tips.contains_key(&g) {
                                blocked_cells.insert(g);
                            }
                        }
                    }
                }
            }

            // Block every valid pin stem from body_point up to (excluding) connection_point.
            for pin in &unit.pins {
                if pin.hide {
                    continue;
                }
                let (Ok(tip_g), Ok(body_g)) = (
                    GridPoint::try_from_world(pin.connection_point),
                    GridPoint::try_from_world(pin.body_point),
                ) else {
                    continue;
                };
                for g in rasterize_orthogonal_or_line(body_g, tip_g) {
                    if g != tip_g && !pin_tips.contains_key(&g) {
                        blocked_cells.insert(g);
                    }
                }
            }
        }

        let (g_min, g_max) = if world_bounds.is_valid()
            && let (Ok(mn), Ok(mx)) = (
                GridPoint::try_from_world(WorldPoint::new(world_bounds.min_x, world_bounds.min_y)),
                GridPoint::try_from_world(WorldPoint::new(world_bounds.max_x, world_bounds.max_y)),
            ) {
            (mn, mx)
        } else if let Some((mn, mx)) = valid_bounds {
            (mn, mx)
        } else {
            (GridPoint::new(0, 0), GridPoint::new(0, 0))
        };

        Self {
            blocked_cells,
            pin_tips,
            occ_h_edges: HashMap::new(),
            occ_v_edges: HashMap::new(),
            cell_has_h: HashMap::new(),
            cell_has_v: HashMap::new(),
            occ_corners: HashMap::new(),
            global_min: GridPoint::new(
                g_min.x.saturating_sub(WIDE_WINDOW_MARGIN_CELLS),
                g_min.y.saturating_sub(WIDE_WINDOW_MARGIN_CELLS),
            ),
            global_max: GridPoint::new(
                g_max.x.saturating_add(WIDE_WINDOW_MARGIN_CELLS),
                g_max.y.saturating_add(WIDE_WINDOW_MARGIN_CELLS),
            ),
        }
    }

    fn register_routed_net(&mut self, routed: &RoutedNet) {
        let mut horiz_counts: HashMap<GridPoint, u8> = HashMap::new();
        let mut vert_counts: HashMap<GridPoint, u8> = HashMap::new();

        for &edge in &routed.grid_edges {
            let (a, b) = edge.endpoints();
            match edge {
                GridEdge::Horizontal { x, y } => {
                    self.occ_h_edges.insert((x, y), routed.net_name.clone());
                    self.cell_has_h.insert(a, routed.net_name.clone());
                    self.cell_has_h.insert(b, routed.net_name.clone());
                    *horiz_counts.entry(a).or_default() += 1;
                    *horiz_counts.entry(b).or_default() += 1;
                }
                GridEdge::Vertical { x, y } => {
                    self.occ_v_edges.insert((x, y), routed.net_name.clone());
                    self.cell_has_v.insert(a, routed.net_name.clone());
                    self.cell_has_v.insert(b, routed.net_name.clone());
                    *vert_counts.entry(a).or_default() += 1;
                    *vert_counts.entry(b).or_default() += 1;
                }
            }
        }

        // Any cell where a net bends (has both H and V) or terminates (degree 1) is a corner/endpoint
        // that foreign nets must never touch. Every H+V cell is in `horiz_counts` and covered here;
        // the second loop only needs vertical-only endpoints (`vc == 1`).
        for (&pt, &hc) in &horiz_counts {
            let vc = vert_counts.get(&pt).copied().unwrap_or(0);
            if vc > 0 || hc == 1 {
                self.occ_corners.insert(pt, routed.net_name.clone());
            }
        }
        for (&pt, &vc) in &vert_counts {
            if vc == 1 {
                self.occ_corners.insert(pt, routed.net_name.clone());
            }
        }
    }

    fn is_cell_blocked_for_net(
        &self,
        cell: GridPoint,
        net_name: &str,
        goal: GridPoint,
        allow_foreign_wire_cross: bool,
    ) -> bool {
        if cell == goal {
            return false;
        }
        if self.blocked_cells.contains(&cell) {
            return true;
        }
        if let Some(owner) = self.pin_tips.get(&cell)
            && owner.as_deref() != Some(net_name)
        {
            return true;
        }
        if allow_foreign_wire_cross
            && let Some(corner_owner) = self.occ_corners.get(&cell)
            && corner_owner != net_name
        {
            return true;
        }
        false
    }

    /// Evaluates moving from `cur` to `next` along `dir` for `net_name`.
    /// Returns `None` if forbidden, or `Some(step_cost)` if allowed.
    fn edge_step_cost(
        &self,
        cur: GridPoint,
        next: GridPoint,
        dir: Dir,
        net_name: &str,
        same_net_edges: &HashSet<GridEdge>,
        goal: GridPoint,
    ) -> Option<u32> {
        let edge = GridEdge::between(cur, next)?;

        // If the same net already owns this edge, traverse it cheaply to form clean trunks.
        if same_net_edges.contains(&edge) {
            return Some(SAME_NET_STEP_COST);
        }

        // Forbidden: collinear overlap with any foreign net's edge.
        match edge {
            GridEdge::Horizontal { x, y } => {
                if let Some(owner) = self.occ_h_edges.get(&(x, y))
                    && owner != net_name
                {
                    return None;
                }
            }
            GridEdge::Vertical { x, y } => {
                if let Some(owner) = self.occ_v_edges.get(&(x, y))
                    && owner != net_name
                {
                    return None;
                }
            }
        }

        if self.is_cell_blocked_for_net(next, net_name, goal, true) {
            return None;
        }

        // If `cur` lies on a foreign net's wire, we can only leave `cur` perpendicularly
        // (i.e. straight across, no turning on top of a foreign wire).
        if dir.is_horizontal()
            && self
                .cell_has_h
                .get(&cur)
                .is_some_and(|owner| owner != net_name)
        {
            return None;
        }
        if !dir.is_horizontal()
            && self
                .cell_has_v
                .get(&cur)
                .is_some_and(|owner| owner != net_name)
        {
            return None;
        }

        // Entering `next`: if `next` has a perpendicular foreign wire, charge a crossing penalty.
        let crosses_foreign = if dir.is_horizontal() {
            self.cell_has_v
                .get(&next)
                .is_some_and(|owner| owner != net_name)
        } else {
            self.cell_has_h
                .get(&next)
                .is_some_and(|owner| owner != net_name)
        };

        if crosses_foreign {
            Some(STEP_COST + CROSSING_PENALTY)
        } else {
            Some(STEP_COST)
        }
    }
}

fn rasterize_orthogonal_or_line(a: GridPoint, b: GridPoint) -> Vec<GridPoint> {
    let dx = i64::from(b.x) - i64::from(a.x);
    let dy = i64::from(b.y) - i64::from(a.y);
    let steps = dx.unsigned_abs().max(dy.unsigned_abs());
    if steps == 0 {
        return vec![a];
    }
    if steps > MAX_FALLBACK_MANHATTAN_CELLS {
        return Vec::new();
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "grid/pixel coordinate values are bounded within target integer range"
    )]
    let mut pts = Vec::with_capacity((steps as usize) + 1);
    #[expect(
        clippy::cast_possible_wrap,
        reason = "bounded non-negative grid coordinate fits within signed integer range"
    )]
    let steps_i64 = steps as i64;
    for i in 0..=steps_i64 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "grid/pixel coordinate values are bounded within target integer range"
        )]
        let x = (i64::from(a.x) + dx * i / steps_i64) as i32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "grid/pixel coordinate values are bounded within target integer range"
        )]
        let y = (i64::from(a.y) + dy * i / steps_i64) as i32;
        pts.push(GridPoint::new(x, y));
    }
    pts
}

fn direct_l_segments(start: GridPoint, goal: GridPoint) -> Vec<WireSegment> {
    let start_w = start.to_world();
    let goal_w = goal.to_world();
    if start.x == goal.x || start.y == goal.y {
        vec![WireSegment::new(start_w, goal_w)]
    } else {
        let corner_w = GridPoint::new(goal.x, start.y).to_world();
        vec![
            WireSegment::new(start_w, corner_w),
            WireSegment::new(corner_w, goal_w),
        ]
    }
}

/// Routes a single multi-pin signal Net using a deterministic Manhattan MST + orthogonal A*.
fn route_single_net(
    net_name: &str,
    endpoints: Vec<RoutedPinEndpoint>,
    obstacles: &ObstacleMap,
    layout_version: u64,
) -> RoutedNet {
    let pairs = build_mst_pairs(&endpoints);
    let mut net_edges: HashSet<GridEdge> = HashSet::new();
    let mut degraded_segments: Vec<WireSegment> = Vec::new();
    let mut fallback_diagnostic: Option<RoutingDiagnostic> = None;

    for (i, j) in pairs {
        let start = &endpoints[i];
        let goal = &endpoints[j];
        if start.grid == goal.grid {
            continue;
        }

        let start_dir = Dir::from_outward_vec(start.outward_dir);

        // Try tight bounding window first for sub-millisecond performance, then full-board window.
        let tight_min = GridPoint::new(
            start
                .grid
                .x
                .min(goal.grid.x)
                .saturating_sub(TIGHT_WINDOW_MARGIN_CELLS),
            start
                .grid
                .y
                .min(goal.grid.y)
                .saturating_sub(TIGHT_WINDOW_MARGIN_CELLS),
        );
        let tight_max = GridPoint::new(
            start
                .grid
                .x
                .max(goal.grid.x)
                .saturating_add(TIGHT_WINDOW_MARGIN_CELLS),
            start
                .grid
                .y
                .max(goal.grid.y)
                .saturating_add(TIGHT_WINDOW_MARGIN_CELLS),
        );

        let path = astar_orthogonal(
            start.grid, start_dir, goal.grid, net_name, obstacles, &net_edges, tight_min, tight_max,
        )
        .or_else(|| {
            astar_orthogonal(
                start.grid,
                start_dir,
                goal.grid,
                net_name,
                obstacles,
                &net_edges,
                obstacles.global_min,
                obstacles.global_max,
            )
        });

        if let Some(routed_path) = path.or_else(|| fallback_l_path(start.grid, goal.grid)) {
            for win in routed_path.windows(2) {
                if let Some(edge) = GridEdge::between(win[0], win[1]) {
                    net_edges.insert(edge);
                }
            }
        } else {
            degraded_segments.extend(direct_l_segments(start.grid, goal.grid));
            if fallback_diagnostic.is_none() {
                let span = start.grid.manhattan_u64(goal.grid);
                fallback_diagnostic = Some(RoutingDiagnostic {
                    net_name: net_name.to_owned(),
                    reason: RoutingSkipReason::FallbackDegraded,
                    detail: format!(
                        "fallback span {span} cells exceeds MAX_FALLBACK_MANHATTAN_CELLS ({MAX_FALLBACK_MANHATTAN_CELLS}); rendered with O(1) 2-segment fallback"
                    ),
                });
            }
        }
    }

    let mut sorted_edges: Vec<GridEdge> = net_edges.iter().copied().collect();
    sorted_edges.sort();

    let pin_set: HashSet<GridPoint> = endpoints.iter().map(|e| e.grid).collect();
    let mut segments = simplify_edges_to_segments(&sorted_edges);
    segments.extend(degraded_segments);
    let junctions = compute_junctions(&sorted_edges, &pin_set);

    let bounds = segments
        .iter()
        .map(|s| s.bounds())
        .reduce(|mut acc, r| {
            acc.expand_rect(r);
            acc
        })
        .unwrap_or_else(|| WorldRect::from_point(endpoints[0].connection_point));

    RoutedNet {
        net_name: net_name.to_owned(),
        segments,
        junctions,
        bounds,
        endpoints,
        route_version: layout_version,
        fallback_diagnostic,
        grid_edges: sorted_edges,
    }
}

/// Prim's Minimum Spanning Tree over Pin endpoints by Manhattan distance (deterministic tie-break).
fn build_mst_pairs(endpoints: &[RoutedPinEndpoint]) -> Vec<(usize, usize)> {
    let n = endpoints.len();
    if n < 2 {
        return Vec::new();
    }
    let mut in_tree = vec![false; n];
    in_tree[0] = true;
    let mut pairs = Vec::with_capacity(n - 1);

    for _ in 1..n {
        let mut best: Option<(u32, usize, usize)> = None;
        for (u, &u_in) in in_tree.iter().enumerate() {
            if !u_in {
                continue;
            }
            for (v, &v_in) in in_tree.iter().enumerate() {
                if v_in {
                    continue;
                }
                let d = endpoints[u].grid.manhattan(endpoints[v].grid);
                if best.is_none_or(|(bd, _, _)| d < bd) {
                    best = Some((d, u, v));
                }
            }
        }
        if let Some((_, u, v)) = best {
            in_tree[v] = true;
            pairs.push((u, v));
        }
    }
    pairs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeapNode {
    f_score: u32,
    g_score: u32,
    state_idx: u32,
}

impl Ord for HeapNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_score
            .cmp(&self.f_score)
            .then_with(|| other.g_score.cmp(&self.g_score))
            .then_with(|| other.state_idx.cmp(&self.state_idx))
    }
}

impl PartialOrd for HeapNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Fast flat-array orthogonal A* search between `start` and `goal` within `[win_min, win_max]`.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit rendering/mutation parameters kept flat without wrapper struct"
)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "bounded A* grid coordinates and state indices (<= 2_000_000) fit in i32/u32"
)]
fn astar_orthogonal(
    start: GridPoint,
    start_dir: Dir,
    goal: GridPoint,
    net_name: &str,
    obstacles: &ObstacleMap,
    same_net_edges: &HashSet<GridEdge>,
    win_min: GridPoint,
    win_max: GridPoint,
) -> Option<Vec<GridPoint>> {
    let min_x = win_min.x.min(start.x.min(goal.x));
    let max_x = win_max.x.max(start.x.max(goal.x));
    let min_y = win_min.y.min(start.y.min(goal.y));
    let max_y = win_max.y.max(start.y.max(goal.y));

    let width = usize::try_from(i64::from(max_x) - i64::from(min_x) + 1).ok()?;
    let height = usize::try_from(i64::from(max_y) - i64::from(min_y) + 1).ok()?;
    let total_states = width.checked_mul(height)?.checked_mul(4)?;
    if total_states > 2_000_000 {
        return None;
    }

    let encode = |pt: GridPoint, dir: Dir| -> usize {
        let lx = pt.x.abs_diff(min_x) as usize;
        let ly = pt.y.abs_diff(min_y) as usize;
        ((ly * width + lx) << 2) | dir.index()
    };

    let decode = |state: usize| -> (GridPoint, Dir) {
        let dir = Dir::from_index(state & 3);
        let cell = state >> 2;
        let ly = cell / width;
        let lx = cell % width;
        let pt = GridPoint::new(min_x + lx as i32, min_y + ly as i32);
        (pt, dir)
    };

    let mut g_scores = vec![u32::MAX; total_states];
    let mut came_from = vec![u32::MAX; total_states];
    let mut open = BinaryHeap::new();

    let start_state = encode(start, start_dir);
    g_scores[start_state] = 0;
    open.push(HeapNode {
        f_score: start.manhattan(goal).saturating_mul(STEP_COST),
        g_score: 0,
        state_idx: start_state as u32,
    });

    let mut expansions = 0_usize;

    while let Some(node) = open.pop() {
        let cur_state = node.state_idx as usize;
        if node.g_score > g_scores[cur_state] {
            continue;
        }
        let (cur_pt, cur_dir) = decode(cur_state);

        if cur_pt == goal {
            let mut path = Vec::new();
            let mut s = cur_state;
            loop {
                let (pt, _) = decode(s);
                path.push(pt);
                let prev = came_from[s];
                if prev == u32::MAX {
                    break;
                }
                s = prev as usize;
            }
            path.reverse();
            return Some(path);
        }

        expansions += 1;
        if expansions > MAX_ASTAR_EXPANSIONS {
            return None;
        }

        for next_dir in Dir::ALL {
            let Some(next_pt) = cur_pt.checked_step(next_dir) else {
                continue;
            };
            if next_pt.x < min_x || next_pt.x > max_x || next_pt.y < min_y || next_pt.y > max_y {
                continue;
            }

            let Some(base_step) =
                obstacles.edge_step_cost(cur_pt, next_pt, next_dir, net_name, same_net_edges, goal)
            else {
                continue;
            };

            let bend = if next_dir == cur_dir { 0 } else { BEND_PENALTY };
            let tentative_g = node.g_score.saturating_add(base_step).saturating_add(bend);
            let next_state = encode(next_pt, next_dir);

            if tentative_g < g_scores[next_state] {
                g_scores[next_state] = tentative_g;
                came_from[next_state] = cur_state as u32;
                let h = next_pt.manhattan(goal).saturating_mul(STEP_COST);
                open.push(HeapNode {
                    f_score: tentative_g.saturating_add(h),
                    g_score: tentative_g,
                    state_idx: next_state as u32,
                });
            }
        }
    }

    None
}

/// Simple orthogonal L-shaped fallback used only if a pin is completely enclosed,
/// capped at [`MAX_FALLBACK_MANHATTAN_CELLS`].
fn fallback_l_path(start: GridPoint, goal: GridPoint) -> Option<Vec<GridPoint>> {
    let span = start.manhattan_u64(goal);
    if span > MAX_FALLBACK_MANHATTAN_CELLS {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "grid/pixel coordinate values are bounded within target integer range"
    )]
    let mut path = Vec::with_capacity((span as usize) + 1);
    path.push(start);
    let mut x = start.x;
    while x != goal.x {
        match x.cmp(&goal.x) {
            Ordering::Less => x += 1,
            Ordering::Greater => x -= 1,
            Ordering::Equal => break,
        }
        path.push(GridPoint::new(x, start.y));
    }
    let mut y = start.y;
    while y != goal.y {
        match y.cmp(&goal.y) {
            Ordering::Less => y += 1,
            Ordering::Greater => y -= 1,
            Ordering::Equal => break,
        }
        path.push(GridPoint::new(goal.x, y));
    }
    Some(path)
}

/// Merges contiguous unit grid edges into maximal straight horizontal and vertical [`WireSegment`]s.
fn simplify_edges_to_segments(edges: &[GridEdge]) -> Vec<WireSegment> {
    let mut horiz: BTreeMap<i32, BTreeSet<i32>> = BTreeMap::new();
    let mut vert: BTreeMap<i32, BTreeSet<i32>> = BTreeMap::new();

    for &edge in edges {
        match edge {
            GridEdge::Horizontal { x, y } => {
                horiz.entry(y).or_default().insert(x);
            }
            GridEdge::Vertical { x, y } => {
                vert.entry(x).or_default().insert(y);
            }
        }
    }

    let mut segments = Vec::new();

    for (y, xs) in horiz {
        let mut iter = xs.into_iter();
        if let Some(mut run_start) = iter.next() {
            let mut run_end = run_start.saturating_add(1);
            for x in iter {
                if x == run_end {
                    run_end = x.saturating_add(1);
                } else {
                    segments.push(WireSegment::new(
                        GridPoint::new(run_start, y).to_world(),
                        GridPoint::new(run_end, y).to_world(),
                    ));
                    run_start = x;
                    run_end = x.saturating_add(1);
                }
            }
            segments.push(WireSegment::new(
                GridPoint::new(run_start, y).to_world(),
                GridPoint::new(run_end, y).to_world(),
            ));
        }
    }

    for (x, ys) in vert {
        let mut iter = ys.into_iter();
        if let Some(mut run_start) = iter.next() {
            let mut run_end = run_start.saturating_add(1);
            for y in iter {
                if y == run_end {
                    run_end = y.saturating_add(1);
                } else {
                    segments.push(WireSegment::new(
                        GridPoint::new(x, run_start).to_world(),
                        GridPoint::new(x, run_end).to_world(),
                    ));
                    run_start = y;
                    run_end = y.saturating_add(1);
                }
            }
            segments.push(WireSegment::new(
                GridPoint::new(x, run_start).to_world(),
                GridPoint::new(x, run_end).to_world(),
            ));
        }
    }

    segments
}

/// Computes junction dots where 3+ wire edges meet (or 2+ edges meet a Pin endpoint).
fn compute_junctions(edges: &[GridEdge], pins: &HashSet<GridPoint>) -> Vec<WorldPoint> {
    let mut degrees: BTreeMap<GridPoint, usize> = BTreeMap::new();
    for &edge in edges {
        let (a, b) = edge.endpoints();
        *degrees.entry(a).or_default() += 1;
        *degrees.entry(b).or_default() += 1;
    }

    degrees
        .into_iter()
        .filter(|(pt, deg)| *deg >= 3 || (*deg >= 2 && pins.contains(pt)))
        .map(|(pt, _)| pt.to_world())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::RenderedPin;
    use netloom_core::model::{AssemblyBucket, UnitPlacement};

    fn make_pin(
        number: &str,
        body_pt: GridPoint,
        tip_pt: GridPoint,
        outward_dir: (f64, f64),
        net: Option<&str>,
    ) -> RenderedPin {
        RenderedPin {
            number: number.to_owned(),
            name: String::new(),
            graphic_style: "line".to_owned(),
            connection_point: tip_pt.to_world(),
            body_point: body_pt.to_world(),
            inward_dir: (-outward_dir.0, -outward_dir.1),
            outward_dir,
            state: match net {
                Some(n) => PinState::Connected { net: n.to_owned() },
                None => PinState::Floating,
            },
            power_rail: None,
            hide: false,
            hide_number: false,
            hide_name: false,
            name_offset_mm: 0.0,
        }
    }

    fn make_unit(unit_id: &str, body_bounds: WorldRect, pins: Vec<RenderedPin>) -> UnitScene {
        UnitScene {
            unit_id: unit_id.to_owned(),
            component_id: format!("cmp_{unit_id}"),
            refdes: unit_id.to_owned(),
            display_refdes: unit_id.to_owned(),
            value: String::new(),
            block_name: None,
            assembly_bucket: AssemblyBucket::BasicSmd,
            placement: UnitPlacement {
                x: 0.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
            bounds: body_bounds,
            body_bounds,
            graphics: Vec::new(),
            pins,
            missing_symbol: false,
        }
    }

    fn make_endpoint(
        unit_id: &str,
        pin_number: &str,
        grid: GridPoint,
        outward_dir: (f64, f64),
    ) -> RoutedPinEndpoint {
        RoutedPinEndpoint {
            unit_id: unit_id.to_owned(),
            pin_number: pin_number.to_owned(),
            connection_point: grid.to_world(),
            outward_dir,
            grid,
        }
    }

    fn make_routed_net(net_name: &str, edges: Vec<GridEdge>) -> RoutedNet {
        let segments = simplify_edges_to_segments(&edges);
        let bounds = segments
            .iter()
            .map(|s| s.bounds())
            .reduce(|mut acc, r| {
                acc.expand_rect(r);
                acc
            })
            .unwrap_or_else(|| WorldRect::from_point(WorldPoint::new(0.0, 0.0)));
        RoutedNet {
            net_name: net_name.to_owned(),
            segments,
            junctions: Vec::new(),
            bounds,
            endpoints: Vec::new(),
            route_version: 1,
            fallback_diagnostic: None,
            grid_edges: edges,
        }
    }

    #[test]
    fn grid_point_manhattan_sums_axes() {
        assert_eq!(GridPoint::new(1, 2).manhattan(GridPoint::new(4, 6)), 7);
        assert_eq!(GridPoint::new(0, 0).manhattan(GridPoint::new(5, 0)), 5);
        assert_eq!(GridPoint::new(0, 0).manhattan(GridPoint::new(0, 5)), 5);
    }

    #[test]
    fn dir_index_is_horizontal_and_from_outward_vec() {
        assert_eq!(Dir::Right.index(), 0);
        assert_eq!(Dir::Left.index(), 1);
        assert_eq!(Dir::Down.index(), 2);
        assert_eq!(Dir::Up.index(), 3);

        for d in Dir::ALL {
            assert_eq!(Dir::from_index(d.index()), d);
        }

        assert!(Dir::Right.is_horizontal());
        assert!(Dir::Left.is_horizontal());
        assert!(!Dir::Down.is_horizontal());
        assert!(!Dir::Up.is_horizontal());

        assert_eq!(Dir::from_outward_vec((1.0, 0.0)), Dir::Right);
        assert_eq!(Dir::from_outward_vec((-1.0, 0.0)), Dir::Left);
        assert_eq!(Dir::from_outward_vec((0.0, 1.0)), Dir::Down);
        assert_eq!(Dir::from_outward_vec((0.0, -1.0)), Dir::Up);
        assert_eq!(Dir::from_outward_vec((1.0, 1.0)), Dir::Right);
        assert_eq!(Dir::from_outward_vec((-1.0, 1.0)), Dir::Left);
        assert_eq!(Dir::from_outward_vec((0.0, 0.0)), Dir::Right);
        assert_eq!(Dir::from_outward_vec((0.5, 2.0)), Dir::Down);
        assert_eq!(Dir::from_outward_vec((0.5, -2.0)), Dir::Up);
    }

    #[test]
    fn grid_edge_between_and_endpoints() {
        let h = GridEdge::between(GridPoint::new(3, 5), GridPoint::new(2, 5));
        assert_eq!(h, Some(GridEdge::Horizontal { x: 2, y: 5 }));
        assert_eq!(
            h.unwrap().endpoints(),
            (GridPoint::new(2, 5), GridPoint::new(3, 5))
        );

        let v = GridEdge::between(GridPoint::new(3, 6), GridPoint::new(3, 5));
        assert_eq!(v, Some(GridEdge::Vertical { x: 3, y: 5 }));
        assert_eq!(
            v.unwrap().endpoints(),
            (GridPoint::new(3, 5), GridPoint::new(3, 6))
        );

        // Non-adjacent or diagonal pairs return None.
        assert_eq!(
            GridEdge::between(GridPoint::new(0, 3), GridPoint::new(2, 3)),
            None
        );
        assert_eq!(
            GridEdge::between(GridPoint::new(0, 3), GridPoint::new(1, 5)),
            None
        );
        assert_eq!(
            GridEdge::between(GridPoint::new(2, 0), GridPoint::new(2, 2)),
            None
        );
        assert_eq!(
            GridEdge::between(GridPoint::new(2, 0), GridPoint::new(4, 1)),
            None
        );
    }

    #[test]
    fn wire_segment_orientation_and_strict_interior_boundaries() {
        let horiz = WireSegment::new(WorldPoint::new(0.0, 2.0), WorldPoint::new(10.0, 2.0));
        assert!(horiz.is_horizontal());
        assert!(!horiz.is_vertical());
        assert!(horiz.is_orthogonal());

        let vert = WireSegment::new(WorldPoint::new(2.0, 0.0), WorldPoint::new(2.0, 10.0));
        assert!(!vert.is_horizontal());
        assert!(vert.is_vertical());
        assert!(vert.is_orthogonal());

        let diag = WireSegment::new(WorldPoint::new(0.0, 0.0), WorldPoint::new(10.0, 10.0));
        assert!(!diag.is_horizontal());
        assert!(!diag.is_vertical());
        assert!(!diag.is_orthogonal());

        // Exact 1e-6 delta is strictly NOT horizontal/vertical (`< 1e-6`).
        let almost_horiz = WireSegment::new(WorldPoint::new(0.0, 0.0), WorldPoint::new(10.0, 1e-6));
        assert!(!almost_horiz.is_horizontal());
        let almost_vert = WireSegment::new(WorldPoint::new(0.0, 0.0), WorldPoint::new(1e-6, 10.0));
        assert!(!almost_vert.is_vertical());

        let rect = WorldRect::new(10.0, 20.0, 30.0, 40.0);
        let eps = 1.0;

        // Strictly inside (11..29, 21..39).
        let inside = WireSegment::new(WorldPoint::new(15.0, 25.0), WorldPoint::new(25.0, 35.0));
        assert!(inside.intersects_rect_strict_interior(rect, eps));

        // Exact boundary on each of the four sides must return false.
        let at_min_x = WireSegment::new(WorldPoint::new(5.0, 30.0), WorldPoint::new(11.0, 30.0));
        assert!(!at_min_x.intersects_rect_strict_interior(rect, eps));

        let at_max_x = WireSegment::new(WorldPoint::new(29.0, 30.0), WorldPoint::new(35.0, 30.0));
        assert!(!at_max_x.intersects_rect_strict_interior(rect, eps));

        let at_min_y = WireSegment::new(WorldPoint::new(20.0, 15.0), WorldPoint::new(20.0, 21.0));
        assert!(!at_min_y.intersects_rect_strict_interior(rect, eps));

        let at_max_y = WireSegment::new(WorldPoint::new(20.0, 39.0), WorldPoint::new(20.0, 45.0));
        assert!(!at_max_y.intersects_rect_strict_interior(rect, eps));
    }

    #[test]
    fn update_incremental_invalidates_on_endpoint_count_unit_pin_or_grid_change() {
        let world = WorldRect::new(-20.0, -20.0, 40.0, 40.0);
        let u1 = make_unit(
            "U1",
            WorldRect::new(-10.0, -2.0, -8.0, 2.0),
            vec![make_pin(
                "1",
                GridPoint::new(-6, 0),
                GridPoint::new(0, 0),
                (1.0, 0.0),
                Some("SIG"),
            )],
        );
        let u2 = make_unit(
            "U2",
            WorldRect::new(20.0, -2.0, 22.0, 2.0),
            vec![make_pin(
                "2",
                GridPoint::new(15, 0),
                GridPoint::new(5, 0),
                (-1.0, 0.0),
                Some("SIG"),
            )],
        );
        let prev = RouteCache::build_all(&[u1.clone(), u2.clone()], world, 1);
        let empty_changed = HashSet::new();

        // 1. Extra endpoint added to the same net (zip matches prefix, len differs).
        let u3 = make_unit(
            "U3",
            WorldRect::new(20.0, 20.0, 22.0, 22.0),
            vec![make_pin(
                "3",
                GridPoint::new(15, 16),
                GridPoint::new(5, 6),
                (-1.0, 0.0),
                Some("SIG"),
            )],
        );
        let updated_len = RouteCache::update_incremental(
            &prev,
            &[u1.clone(), u2.clone(), u3],
            &empty_changed,
            world,
            2,
        );
        assert_eq!(updated_len.stats.cache_hits, 0);
        assert_eq!(updated_len.stats.cache_misses, 1);
        assert_eq!(updated_len.nets["SIG"].route_version, 2);

        // 2. Unit ID changed at identical pin_number and grid.
        let mut u2_renamed = u2.clone();
        u2_renamed.unit_id = "U2_NEW".to_owned();
        let updated_uid = RouteCache::update_incremental(
            &prev,
            &[u1.clone(), u2_renamed],
            &empty_changed,
            world,
            3,
        );
        assert_eq!(updated_uid.stats.cache_hits, 0);
        assert_eq!(updated_uid.stats.cache_misses, 1);
        assert_eq!(updated_uid.nets["SIG"].route_version, 3);

        // 3. Pin number changed at identical unit_id and grid.
        let mut u2_repin = u2.clone();
        u2_repin.pins[0].number = "9".to_owned();
        let updated_pin = RouteCache::update_incremental(
            &prev,
            &[u1.clone(), u2_repin],
            &empty_changed,
            world,
            4,
        );
        assert_eq!(updated_pin.stats.cache_hits, 0);
        assert_eq!(updated_pin.stats.cache_misses, 1);
        assert_eq!(updated_pin.nets["SIG"].route_version, 4);

        // 4. Grid coordinate changed at identical unit_id and pin_number.
        let mut u2_moved_pin = u2;
        u2_moved_pin.pins[0].connection_point = GridPoint::new(6, 0).to_world();
        let updated_grid =
            RouteCache::update_incremental(&prev, &[u1, u2_moved_pin], &empty_changed, world, 5);
        assert_eq!(updated_grid.stats.cache_hits, 0);
        assert_eq!(updated_grid.stats.cache_misses, 1);
        assert_eq!(updated_grid.nets["SIG"].route_version, 5);
    }

    #[test]
    fn hit_test_net_selects_strictly_closest_with_deterministic_tie_break() {
        let mut nets = BTreeMap::new();
        nets.insert(
            "NET_A".to_owned(),
            make_routed_net(
                "NET_A",
                vec![
                    GridEdge::Horizontal { x: 0, y: 0 },
                    GridEdge::Horizontal { x: 1, y: 0 },
                    GridEdge::Horizontal { x: 2, y: 0 },
                ],
            ),
        );
        nets.insert(
            "NET_B".to_owned(),
            make_routed_net(
                "NET_B",
                vec![
                    GridEdge::Horizontal { x: 0, y: 2 },
                    GridEdge::Horizontal { x: 1, y: 2 },
                    GridEdge::Horizontal { x: 2, y: 2 },
                ],
            ),
        );
        let cache = RouteCache {
            nets,
            stats: RoutingStats::default(),
        };

        // Closer to NET_B (y = 2.54) than NET_A (y = 0.0).
        assert_eq!(
            cache.hit_test_net(WorldPoint::new(1.27, 2.0), 3.0),
            Some("NET_B")
        );
        // Exact midpoint (y = 1.27): NET_A wins tie-break (strict `<`).
        assert_eq!(
            cache.hit_test_net(WorldPoint::new(1.27, 1.27), 3.0),
            Some("NET_A")
        );
    }

    #[test]
    fn obstacle_map_from_units_negative_body_pin_stems_and_global_bounds() {
        // Negative body bounds exercise `/` vs `%` and `*` on negative coordinates.
        let neg_unit = make_unit("U_NEG", WorldRect::new(-8.0, -8.0, -3.5, -3.5), Vec::new());

        // Pin 1 stem runs (0, 0) -> (3, 0); Pin 2 tip sits on (2, 0).
        let stem_unit = make_unit(
            "U_STEM",
            WorldRect::new(-1.0, -1.0, -0.5, -0.5),
            vec![
                make_pin(
                    "1",
                    GridPoint::new(0, 0),
                    GridPoint::new(3, 0),
                    (1.0, 0.0),
                    Some("A"),
                ),
                make_pin(
                    "2",
                    GridPoint::new(2, 2),
                    GridPoint::new(2, 0),
                    (0.0, -1.0),
                    Some("B"),
                ),
            ],
        );

        let world = WorldRect::new(
            10.0 * ROUTE_GRID_MM,
            20.0 * ROUTE_GRID_MM,
            30.0 * ROUTE_GRID_MM,
            40.0 * ROUTE_GRID_MM,
        );
        let map = ObstacleMap::from_units(&[neg_unit, stem_unit], world);

        // Negative body cells at (-3, -3) (-3.81 mm), (-4, -4) (-5.08 mm), and (-5, -5) (-6.35 mm) must be blocked.
        assert!(map.blocked_cells.contains(&GridPoint::new(-3, -3)));
        assert!(map.blocked_cells.contains(&GridPoint::new(-4, -4)));
        assert!(map.blocked_cells.contains(&GridPoint::new(-5, -5)));

        // Pin 1 stem cell (1, 0) is blocked; pin 2 tip (2, 0) and pin 1 tip (3, 0) are NOT blocked.
        assert!(map.blocked_cells.contains(&GridPoint::new(1, 0)));
        assert!(!map.blocked_cells.contains(&GridPoint::new(2, 0)));
        assert!(!map.blocked_cells.contains(&GridPoint::new(3, 0)));

        // Global bounds match world grid bounds +/- WIDE_WINDOW_MARGIN_CELLS.
        assert_eq!(
            map.global_min,
            GridPoint::new(10 - WIDE_WINDOW_MARGIN_CELLS, 20 - WIDE_WINDOW_MARGIN_CELLS)
        );
        assert_eq!(
            map.global_max,
            GridPoint::new(30 + WIDE_WINDOW_MARGIN_CELLS, 40 + WIDE_WINDOW_MARGIN_CELLS)
        );
    }

    #[test]
    fn obstacle_map_register_routed_net_tracks_corners_and_endpoints() {
        let mut map = ObstacleMap::from_units(&[], WorldRect::new(0.0, 0.0, 20.0, 20.0));

        // Straight horizontal wire (0,0)-(1,0)-(2,0): endpoints (0,0) & (2,0) are corners; (1,0) is not.
        let horiz_net = make_routed_net(
            "H",
            vec![
                GridEdge::Horizontal { x: 0, y: 0 },
                GridEdge::Horizontal { x: 1, y: 0 },
            ],
        );
        map.register_routed_net(&horiz_net);
        assert_eq!(
            map.occ_corners.get(&GridPoint::new(0, 0)),
            Some(&"H".to_owned())
        );
        assert_eq!(
            map.occ_corners.get(&GridPoint::new(2, 0)),
            Some(&"H".to_owned())
        );
        assert!(!map.occ_corners.contains_key(&GridPoint::new(1, 0)));

        // Straight vertical wire (5,0)-(5,1)-(5,2): endpoints (5,0) & (5,2) are corners; (5,1) is not.
        let vert_net = make_routed_net(
            "V",
            vec![
                GridEdge::Vertical { x: 5, y: 0 },
                GridEdge::Vertical { x: 5, y: 1 },
            ],
        );
        map.register_routed_net(&vert_net);
        assert_eq!(
            map.occ_corners.get(&GridPoint::new(5, 0)),
            Some(&"V".to_owned())
        );
        assert_eq!(
            map.occ_corners.get(&GridPoint::new(5, 2)),
            Some(&"V".to_owned())
        );
        assert!(!map.occ_corners.contains_key(&GridPoint::new(5, 1)));

        // 4-way '+' junction on the same net: hc == 2 and vc == 2 at (1, 5), which must still
        // be recorded as a corner via `vc > 0`.
        let cross_net = make_routed_net(
            "X",
            vec![
                GridEdge::Horizontal { x: 0, y: 5 },
                GridEdge::Horizontal { x: 1, y: 5 },
                GridEdge::Vertical { x: 1, y: 4 },
                GridEdge::Vertical { x: 1, y: 5 },
            ],
        );
        map.register_routed_net(&cross_net);
        assert_eq!(
            map.occ_corners.get(&GridPoint::new(1, 5)),
            Some(&"X".to_owned())
        );
    }

    #[test]
    fn obstacle_map_is_cell_blocked_and_edge_step_cost_foreign_vs_same_net() {
        let mut map = ObstacleMap::from_units(&[], WorldRect::new(0.0, 0.0, 20.0, 20.0));
        let empty = HashSet::new();
        let far_goal = GridPoint::new(99, 99);

        // Register NET_A with a single horizontal edge (0,0)-(1,0) and a single vertical edge (4,0)-(4,1),
        // plus a 2-edge vertical wire (7,0)-(7,1)-(7,2) and a 2-edge horizontal wire (0,5)-(1,5)-(2,5).
        let net_a = make_routed_net(
            "NET_A",
            vec![
                GridEdge::Horizontal { x: 0, y: 0 },
                GridEdge::Vertical { x: 4, y: 0 },
                GridEdge::Vertical { x: 7, y: 0 },
                GridEdge::Vertical { x: 7, y: 1 },
                GridEdge::Horizontal { x: 0, y: 5 },
                GridEdge::Horizontal { x: 1, y: 5 },
            ],
        );
        map.register_routed_net(&net_a);

        let cost = |a: (i32, i32), b: (i32, i32), dir: Dir, net: &str| {
            map.edge_step_cost(
                GridPoint::new(a.0, a.1),
                GridPoint::new(b.0, b.1),
                dir,
                net,
                &empty,
                far_goal,
            )
        };

        // Corner at (0,0): blocked for NET_B, allowed for NET_A.
        assert!(map.is_cell_blocked_for_net(GridPoint::new(0, 0), "NET_B", far_goal, true));
        assert!(!map.is_cell_blocked_for_net(GridPoint::new(0, 0), "NET_A", far_goal, true));

        // Collinear horizontal edge (0,0)-(1,0): forbidden for NET_B, allowed for NET_A.
        assert_eq!(cost((0, 0), (1, 0), Dir::Right, "NET_B"), None);
        assert_eq!(cost((0, 0), (1, 0), Dir::Right, "NET_A"), Some(STEP_COST));

        // Collinear vertical edge (4,0)-(4,1): forbidden for NET_B, allowed for NET_A.
        assert_eq!(cost((4, 0), (4, 1), Dir::Down, "NET_B"), None);
        assert_eq!(cost((4, 0), (4, 1), Dir::Down, "NET_A"), Some(STEP_COST));

        // Leaving cell_has_h at (1,0) horizontally onto unoccupied (1,0)-(2,0):
        // forbidden for NET_B, allowed for NET_A.
        assert_eq!(cost((1, 0), (2, 0), Dir::Right, "NET_B"), None);
        assert_eq!(cost((1, 0), (2, 0), Dir::Right, "NET_A"), Some(STEP_COST));

        // Leaving cell_has_v at (4,1) vertically onto unoccupied (4,1)-(4,2):
        // forbidden for NET_B, allowed for NET_A; leaving horizontally is allowed for NET_B.
        assert_eq!(cost((4, 1), (4, 2), Dir::Down, "NET_B"), None);
        assert_eq!(cost((4, 1), (4, 2), Dir::Down, "NET_A"), Some(STEP_COST));
        assert_eq!(cost((4, 1), (5, 1), Dir::Right, "NET_B"), Some(STEP_COST));

        // Entering vertical wire middle (7,1) horizontally: crossing penalty for NET_B, none for NET_A.
        assert_eq!(
            cost((6, 1), (7, 1), Dir::Right, "NET_B"),
            Some(STEP_COST + CROSSING_PENALTY)
        );
        assert_eq!(cost((6, 1), (7, 1), Dir::Right, "NET_A"), Some(STEP_COST));

        // Entering horizontal wire middle (1,5) vertically: crossing penalty for NET_B, none for NET_A.
        assert_eq!(
            cost((1, 4), (1, 5), Dir::Down, "NET_B"),
            Some(STEP_COST + CROSSING_PENALTY)
        );
        assert_eq!(cost((1, 4), (1, 5), Dir::Down, "NET_A"), Some(STEP_COST));
    }

    #[test]
    fn rasterize_orthogonal_or_line_handles_zero_axis_and_diagonal() {
        assert_eq!(
            rasterize_orthogonal_or_line(GridPoint::new(3, 4), GridPoint::new(3, 4)),
            vec![GridPoint::new(3, 4)]
        );
        assert_eq!(
            rasterize_orthogonal_or_line(GridPoint::new(2, 5), GridPoint::new(5, 5)),
            vec![
                GridPoint::new(2, 5),
                GridPoint::new(3, 5),
                GridPoint::new(4, 5),
                GridPoint::new(5, 5),
            ]
        );
        assert_eq!(
            rasterize_orthogonal_or_line(GridPoint::new(2, 3), GridPoint::new(2, 6)),
            vec![
                GridPoint::new(2, 3),
                GridPoint::new(2, 4),
                GridPoint::new(2, 5),
                GridPoint::new(2, 6),
            ]
        );
        assert_eq!(
            rasterize_orthogonal_or_line(GridPoint::new(1, 2), GridPoint::new(3, 6)),
            vec![
                GridPoint::new(1, 2),
                GridPoint::new(1, 3),
                GridPoint::new(2, 4),
                GridPoint::new(2, 5),
                GridPoint::new(3, 6),
            ]
        );
    }

    #[test]
    fn route_single_net_tight_window_margins_all_four_sides() {
        let world = WorldRect::new(-100.0, -100.0, 100.0, 100.0);

        // 1. tight_min.x: start=(10,0), goal=(10,4). Wall at y=2 for x in -4..=25.
        // Short detour goes left at x=-5 (inside 10 - 22 = -12, outside 10 / 22 = 0 and 10 + 22 = 32);
        // long detour goes right at x=26 (inside 10 + 22 = 32).
        let mut obs_min_x = ObstacleMap::from_units(&[], world);
        for x in -4..=25 {
            obs_min_x.blocked_cells.insert(GridPoint::new(x, 2));
        }
        let r_min_x = route_single_net(
            "MIN_X",
            vec![
                make_endpoint("U1", "1", GridPoint::new(10, 0), (0.0, 1.0)),
                make_endpoint("U2", "1", GridPoint::new(10, 4), (0.0, -1.0)),
            ],
            &obs_min_x,
            1,
        );
        assert!(
            r_min_x
                .grid_edges
                .iter()
                .any(|e| matches!(e, GridEdge::Vertical { x: -5, y: 2 }))
        );

        // 2. tight_max.x: start=(0,0), goal=(0,4). Wall at y=2 for x in -15..=2.
        // Short detour goes right at x=3 (inside 0 + 22 = 22, outside 0 - 22 and 0 * 22 = 0);
        // long detour goes left at x=-16 (inside 0 - 22 = -22).
        let mut obs_max_x = ObstacleMap::from_units(&[], world);
        for x in -15..=2 {
            obs_max_x.blocked_cells.insert(GridPoint::new(x, 2));
        }
        let r_max_x = route_single_net(
            "MAX_X",
            vec![
                make_endpoint("U1", "1", GridPoint::new(0, 0), (0.0, 1.0)),
                make_endpoint("U2", "1", GridPoint::new(0, 4), (0.0, -1.0)),
            ],
            &obs_max_x,
            1,
        );
        assert!(
            r_max_x
                .grid_edges
                .iter()
                .any(|e| matches!(e, GridEdge::Vertical { x: 3, y: 2 }))
        );

        // 3. tight_min.y: start=(0,10), goal=(4,10). Wall at x=2 for y in -4..=25.
        // Short detour goes up at y=-5 (inside 10 - 22 = -12, outside 10 / 22 = 0 and 10 + 22 = 32);
        // long detour goes down at y=26.
        let mut obs_min_y = ObstacleMap::from_units(&[], world);
        for y in -4..=25 {
            obs_min_y.blocked_cells.insert(GridPoint::new(2, y));
        }
        let r_min_y = route_single_net(
            "MIN_Y",
            vec![
                make_endpoint("U1", "1", GridPoint::new(0, 10), (1.0, 0.0)),
                make_endpoint("U2", "1", GridPoint::new(4, 10), (-1.0, 0.0)),
            ],
            &obs_min_y,
            1,
        );
        assert!(
            r_min_y
                .grid_edges
                .iter()
                .any(|e| matches!(e, GridEdge::Horizontal { x: 2, y: -5 }))
        );

        // 4. tight_max.y: start=(0,0), goal=(4,0). Wall at x=2 for y in -15..=2.
        // Short detour goes down at y=3 (inside 0 + 22 = 22, outside 0 - 22 and 0 * 22 = 0);
        // long detour goes up at y=-16.
        let mut obs_max_y = ObstacleMap::from_units(&[], world);
        for y in -15..=2 {
            obs_max_y.blocked_cells.insert(GridPoint::new(2, y));
        }
        let r_max_y = route_single_net(
            "MAX_Y",
            vec![
                make_endpoint("U1", "1", GridPoint::new(0, 0), (1.0, 0.0)),
                make_endpoint("U2", "1", GridPoint::new(4, 0), (-1.0, 0.0)),
            ],
            &obs_max_y,
            1,
        );
        assert!(
            r_max_y
                .grid_edges
                .iter()
                .any(|e| matches!(e, GridEdge::Horizontal { x: 2, y: 3 }))
        );
    }

    #[test]
    fn build_mst_pairs_picks_strictly_shorter_edge_with_deterministic_tie_break() {
        let eps = vec![
            make_endpoint("U1", "1", GridPoint::new(0, 0), (1.0, 0.0)),
            make_endpoint("U2", "1", GridPoint::new(10, 0), (-1.0, 0.0)),
            make_endpoint("U3", "1", GridPoint::new(2, 0), (-1.0, 0.0)),
        ];
        assert_eq!(build_mst_pairs(&eps), vec![(0, 2), (2, 1)]);

        // Equidistant from U1: index 1 wins tie-break (strict `<`).
        let tied = vec![
            make_endpoint("U1", "1", GridPoint::new(0, 0), (1.0, 0.0)),
            make_endpoint("U2", "1", GridPoint::new(3, 0), (-1.0, 0.0)),
            make_endpoint("U3", "1", GridPoint::new(0, 3), (0.0, -1.0)),
        ];
        assert_eq!(build_mst_pairs(&tied), vec![(0, 1), (0, 2)]);
    }

    #[test]
    fn astar_orthogonal_single_cell_corridors_and_state_limit() {
        let obs = ObstacleMap::from_units(&[], WorldRect::new(0.0, 0.0, 10.0, 10.0));
        let empty = HashSet::new();

        // 1-column vertical corridor (width == 1) and 1-row horizontal corridor (height == 1).
        let v_path = astar_orthogonal(
            GridPoint::new(0, 0),
            Dir::Down,
            GridPoint::new(0, 2),
            "N",
            &obs,
            &empty,
            GridPoint::new(0, 0),
            GridPoint::new(0, 2),
        );
        assert_eq!(
            v_path,
            Some(vec![
                GridPoint::new(0, 0),
                GridPoint::new(0, 1),
                GridPoint::new(0, 2),
            ])
        );

        let h_path = astar_orthogonal(
            GridPoint::new(0, 0),
            Dir::Right,
            GridPoint::new(2, 0),
            "N",
            &obs,
            &empty,
            GridPoint::new(0, 0),
            GridPoint::new(2, 0),
        );
        assert_eq!(
            h_path,
            Some(vec![
                GridPoint::new(0, 0),
                GridPoint::new(1, 0),
                GridPoint::new(2, 0),
            ])
        );

        // Exact state limit: 1000 * 500 * 4 == 2_000_000 -> allowed.
        let at_limit = astar_orthogonal(
            GridPoint::new(0, 0),
            Dir::Right,
            GridPoint::new(1, 0),
            "N",
            &obs,
            &empty,
            GridPoint::new(0, 0),
            GridPoint::new(999, 499),
        );
        assert!(at_limit.is_some());

        // Over state limit: 1000 * 501 * 4 == 2_004_000 > 2_000_000 -> None.
        let over_limit = astar_orthogonal(
            GridPoint::new(0, 0),
            Dir::Right,
            GridPoint::new(1, 0),
            "N",
            &obs,
            &empty,
            GridPoint::new(0, 0),
            GridPoint::new(999, 500),
        );
        assert!(over_limit.is_none());
    }

    #[test]
    fn astar_orthogonal_window_bounds_guard_all_four_edges() {
        let obs = ObstacleMap::from_units(&[], WorldRect::new(0.0, 0.0, 10.0, 10.0));
        let empty = HashSet::new();
        let wmin = GridPoint::new(0, 0);
        let wmax = GridPoint::new(2, 2);

        // Goals sitting directly on each of the four window boundaries must be reachable.
        for (dir, goal) in [
            (Dir::Left, GridPoint::new(0, 1)),
            (Dir::Right, GridPoint::new(2, 1)),
            (Dir::Up, GridPoint::new(1, 0)),
            (Dir::Down, GridPoint::new(1, 2)),
        ] {
            let path = astar_orthogonal(
                GridPoint::new(1, 1),
                dir,
                goal,
                "N",
                &obs,
                &empty,
                wmin,
                wmax,
            );
            assert_eq!(path, Some(vec![GridPoint::new(1, 1), goal]));
        }

        // Expanding from corners (0,0) and (2,2) attempts steps outside all four sides.
        assert!(
            astar_orthogonal(
                GridPoint::new(0, 0),
                Dir::Right,
                GridPoint::new(2, 2),
                "N",
                &obs,
                &empty,
                wmin,
                wmax,
            )
            .is_some()
        );
        assert!(
            astar_orthogonal(
                GridPoint::new(2, 2),
                Dir::Left,
                GridPoint::new(0, 0),
                "N",
                &obs,
                &empty,
                wmin,
                wmax,
            )
            .is_some()
        );
    }

    #[test]
    fn astar_orthogonal_expansion_limit_and_stale_entry_skip() {
        // Build a 1-cell-wide serpentine corridor inside [0..=600] x [0..=200]
        // (601 * 201 * 4 = 483_204 states < 2_000_000).
        // Even rows y = 0, 2, 4, ... are open; odd rows are blocked except at x = 600 (when y%4==1)
        // or x = 0 (when y%4==3).
        let w = 700_i32;
        let h = 100_i32;
        let mut obs = ObstacleMap::from_units(&[], WorldRect::new(0.0, 0.0, 10.0, 10.0));
        for y in (1..=h).step_by(2) {
            let open_x = if y % 4 == 1 { w } else { 0 };
            for x in 0..=w {
                if x != open_x {
                    obs.blocked_cells.insert(GridPoint::new(x, y));
                }
            }
        }

        // Walk the serpentine from (0, 0) to collect the exact cell sequence.
        let mut cells = Vec::with_capacity(MAX_ASTAR_EXPANSIONS + 2);
        let mut x = 0_i32;
        let mut y = 0_i32;
        let mut going_right = true;
        cells.push(GridPoint::new(x, y));
        while cells.len() <= 35_000 {
            if going_right {
                if x < w {
                    x += 1;
                } else {
                    y += 1;
                    cells.push(GridPoint::new(x, y));
                    y += 1;
                    going_right = false;
                }
            } else if x > 0 {
                x -= 1;
            } else {
                y += 1;
                cells.push(GridPoint::new(x, y));
                y += 1;
                going_right = true;
            }
            cells.push(GridPoint::new(x, y));
        }

        let empty = HashSet::new();
        let wmin = GridPoint::new(0, 0);
        let wmax = GridPoint::new(w, h);

        // At k = 30_186 the serpentine reaches MAX_ASTAR_EXPANSIONS exactly; k = 30_187 exceeds it.
        assert!(
            astar_orthogonal(
                cells[0],
                Dir::Right,
                cells[30_186],
                "N",
                &obs,
                &empty,
                wmin,
                wmax,
            )
            .is_some()
        );
        assert!(
            astar_orthogonal(
                cells[0],
                Dir::Right,
                cells[30_187],
                "N",
                &obs,
                &empty,
                wmin,
                wmax,
            )
            .is_none()
        );

        // Add a 2-path detour on row y = -1 that pushes stale higher-g entries into the heap
        // before finding a cheaper path via same_net_edges. At k = 29_989, skipping stale
        // entries keeps expansions <= MAX_ASTAR_EXPANSIONS; expanding stale entries exceeds it.
        let mut obs_stale = obs;
        for bx in 8..=w {
            obs_stale.blocked_cells.insert(GridPoint::new(bx, -1));
        }
        obs_stale
            .cell_has_v
            .insert(GridPoint::new(6, 0), "FOREIGN".to_owned());
        let mut same_net = HashSet::new();
        same_net.insert(GridEdge::Vertical { x: 0, y: -1 });
        for sx in 0..6 {
            same_net.insert(GridEdge::Horizontal { x: sx, y: -1 });
        }
        same_net.insert(GridEdge::Vertical { x: 6, y: -1 });
        let wmin_stale = GridPoint::new(0, -1);

        assert!(
            astar_orthogonal(
                cells[0],
                Dir::Right,
                cells[29_989],
                "N",
                &obs_stale,
                &same_net,
                wmin_stale,
                wmax,
            )
            .is_some()
        );
    }

    #[test]
    fn fallback_l_path_moves_both_axes_in_both_directions() {
        assert_eq!(
            fallback_l_path(GridPoint::new(1, 2), GridPoint::new(3, 4)),
            Some(vec![
                GridPoint::new(1, 2),
                GridPoint::new(2, 2),
                GridPoint::new(3, 2),
                GridPoint::new(3, 3),
                GridPoint::new(3, 4),
            ])
        );
        assert_eq!(
            fallback_l_path(GridPoint::new(3, 4), GridPoint::new(1, 2)),
            Some(vec![
                GridPoint::new(3, 4),
                GridPoint::new(2, 4),
                GridPoint::new(1, 4),
                GridPoint::new(1, 3),
                GridPoint::new(1, 2),
            ])
        );
        assert_eq!(
            fallback_l_path(GridPoint::new(0, -1), GridPoint::new(0, -2)),
            Some(vec![GridPoint::new(0, -1), GridPoint::new(0, -2)])
        );

        // Exact MAX_FALLBACK_MANHATTAN_CELLS boundary succeeds; +1 returns None.
        let cap = i32::try_from(MAX_FALLBACK_MANHATTAN_CELLS).expect("cap fits i32");
        assert!(fallback_l_path(GridPoint::new(0, 0), GridPoint::new(cap, 0)).is_some());
        assert!(fallback_l_path(GridPoint::new(0, 0), GridPoint::new(cap + 1, 0)).is_none());
        assert!(
            fallback_l_path(GridPoint::new(i32::MIN, 0), GridPoint::new(i32::MAX, 0)).is_none()
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn router_boundary_guards_prevent_overflow_poisoning_and_preserve_degraded_diagnostics() {
        // 1. GridPoint::try_from_world exact boundaries & non-finite rejection.
        let max_mm = f64::from(MAX_GRID_COORD) * ROUTE_GRID_MM;
        assert_eq!(
            GridPoint::try_from_world(WorldPoint::new(max_mm, -max_mm)),
            Ok(GridPoint::new(MAX_GRID_COORD, -MAX_GRID_COORD))
        );
        assert_eq!(
            GridPoint::try_from_world(WorldPoint::new(max_mm + ROUTE_GRID_MM, 0.0)),
            Err(GridCoordError::OutOfRange)
        );
        assert_eq!(
            GridPoint::try_from_world(WorldPoint::new(f64::NAN, 0.0)),
            Err(GridCoordError::NonFinite)
        );
        assert_eq!(
            GridPoint::try_from_world(WorldPoint::new(0.0, f64::INFINITY)),
            Err(GridCoordError::NonFinite)
        );

        // 2. Saturating manhattan and extreme A* window spans do not overflow.
        assert_eq!(
            GridPoint::new(i32::MIN, i32::MIN).manhattan(GridPoint::new(i32::MAX, i32::MAX)),
            u32::MAX
        );
        let empty_obs = ObstacleMap::from_units(&[], WorldRect::new(0.0, f64::NAN, 10.0, 10.0));
        assert_eq!(
            empty_obs.global_min,
            GridPoint::new(-WIDE_WINDOW_MARGIN_CELLS, -WIDE_WINDOW_MARGIN_CELLS)
        );
        assert_eq!(
            empty_obs.global_max,
            GridPoint::new(WIDE_WINDOW_MARGIN_CELLS, WIDE_WINDOW_MARGIN_CELLS)
        );
        assert!(
            astar_orthogonal(
                GridPoint::new(i32::MIN, 0),
                Dir::Right,
                GridPoint::new(i32::MAX, 0),
                "EXTREME",
                &empty_obs,
                &HashSet::new(),
                GridPoint::new(i32::MIN, 0),
                GridPoint::new(i32::MAX, 0),
            )
            .is_none()
        );

        // 3. Whole-Net skip on partial invalid pin + valid Net continues routing + poisoned world_bounds.
        let good_u1 = make_unit(
            "u1",
            WorldRect::new(0.0, 0.0, 10.0, 10.0),
            vec![
                make_pin(
                    "1",
                    GridPoint::new(8, 4),
                    GridPoint::new(10, 4),
                    (1.0, 0.0),
                    Some("GOOD_NET"),
                ),
                make_pin(
                    "2",
                    GridPoint::new(8, 6),
                    GridPoint::new(10, 6),
                    (1.0, 0.0),
                    Some("BAD_NET"),
                ),
            ],
        );
        let good_u2 = make_unit(
            "u2",
            WorldRect::new(30.0, 0.0, 40.0, 10.0),
            vec![make_pin(
                "1",
                GridPoint::new(24, 4),
                GridPoint::new(20, 4),
                (-1.0, 0.0),
                Some("GOOD_NET"),
            )],
        );
        let mut nan_pin = make_pin(
            "1",
            GridPoint::new(0, 0),
            GridPoint::new(0, 6),
            (-1.0, 0.0),
            Some("BAD_NET"),
        );
        nan_pin.connection_point = WorldPoint::new(f64::NAN, 7.62);
        let bad_u3 = make_unit("u3", WorldRect::new(0.0, 0.0, 1e9, 1e9), vec![nan_pin]);
        let cache = RouteCache::build_all(
            &[good_u1.clone(), good_u2.clone(), bad_u3],
            WorldRect::new(0.0, f64::NAN, 1e9, 1e9),
            1,
        );
        assert!(cache.nets.contains_key("GOOD_NET"));
        assert!(!cache.nets.contains_key("BAD_NET"));
        assert_eq!(cache.stats.diagnostics.len(), 1);
        assert_eq!(cache.stats.diagnostics[0].net_name, "BAD_NET");
        assert_eq!(
            cache.stats.diagnostics[0].reason,
            RoutingSkipReason::NonFiniteCoordinate
        );

        // 4. Tiered hybrid fallback (> MAX_FALLBACK_MANHATTAN_CELLS) caches degraded RoutedNet and
        // preserves FallbackDegraded diagnostic across unrelated incremental updates.
        let far_cell = i32::try_from(MAX_FALLBACK_MANHATTAN_CELLS).unwrap() + 100;
        let far_x = f64::from(far_cell) * ROUTE_GRID_MM;
        let far_y = 50.0 * ROUTE_GRID_MM;
        let far_u1 = make_unit(
            "far1",
            WorldRect::new(0.0, far_y, 5.0, far_y + 5.0),
            vec![make_pin(
                "1",
                GridPoint::new(0, 50),
                GridPoint::new(0, 50),
                (1.0, 0.0),
                Some("FAR_NET"),
            )],
        );
        let far_u2 = make_unit(
            "far2",
            WorldRect::new(far_x, far_y, far_x + 5.0, far_y + 5.0),
            vec![make_pin(
                "1",
                GridPoint::new(far_cell, 50),
                GridPoint::new(far_cell, 60),
                (-1.0, 0.0),
                Some("FAR_NET"),
            )],
        );
        let units_far = vec![good_u1, good_u2, far_u1, far_u2];
        let cache_far = RouteCache::build_all(
            &units_far,
            WorldRect::new(0.0, 0.0, far_x + 10.0, far_y + 20.0),
            1,
        );
        let far_net = cache_far
            .nets
            .get("FAR_NET")
            .expect("FAR_NET routed via O(1) fallback");
        assert_eq!(far_net.segments.len(), 2);
        assert!(far_net.fallback_diagnostic.is_some());
        assert_eq!(cache_far.stats.diagnostics.len(), 1);
        assert_eq!(
            cache_far.stats.diagnostics[0].reason,
            RoutingSkipReason::FallbackDegraded
        );

        // Unrelated drag preserves FAR_NET from cache AND carries forward its FallbackDegraded diagnostic.
        let mut changed = HashSet::new();
        changed.insert("u1".to_owned());
        let cache_inc = RouteCache::update_incremental(
            &cache_far,
            &units_far,
            &changed,
            WorldRect::new(0.0, 0.0, far_x + 10.0, 20.0),
            2,
        );
        assert_eq!(cache_inc.stats.cache_hits, 1);
        assert_eq!(cache_inc.stats.diagnostics.len(), 1);
        assert_eq!(cache_inc.stats.diagnostics[0].net_name, "FAR_NET");
        assert_eq!(
            cache_inc.stats.diagnostics[0].reason,
            RoutingSkipReason::FallbackDegraded
        );
    }

    #[test]
    fn simplify_edges_to_segments_merges_and_splits_horizontal_and_vertical_runs() {
        let edges = vec![
            GridEdge::Horizontal { x: 0, y: 0 },
            GridEdge::Horizontal { x: 3, y: 0 },
            GridEdge::Vertical { x: 0, y: 0 },
            GridEdge::Vertical { x: 0, y: 1 },
            GridEdge::Vertical { x: 0, y: 4 },
        ];
        let segs = simplify_edges_to_segments(&edges);
        assert_eq!(
            segs,
            vec![
                WireSegment::new(
                    GridPoint::new(0, 0).to_world(),
                    GridPoint::new(1, 0).to_world()
                ),
                WireSegment::new(
                    GridPoint::new(3, 0).to_world(),
                    GridPoint::new(4, 0).to_world()
                ),
                WireSegment::new(
                    GridPoint::new(0, 0).to_world(),
                    GridPoint::new(0, 2).to_world()
                ),
                WireSegment::new(
                    GridPoint::new(0, 4).to_world(),
                    GridPoint::new(0, 5).to_world()
                ),
            ]
        );
    }

    #[test]
    fn compute_junctions_detects_t_junctions_and_pin_pass_throughs() {
        // 1. T-junction at (1, 0) (degree 3, not a pin).
        let t_edges = vec![
            GridEdge::Horizontal { x: 0, y: 0 },
            GridEdge::Horizontal { x: 1, y: 0 },
            GridEdge::Vertical { x: 1, y: 0 },
        ];
        let t_pins: HashSet<GridPoint> = [
            GridPoint::new(0, 0),
            GridPoint::new(2, 0),
            GridPoint::new(1, 1),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            compute_junctions(&t_edges, &t_pins),
            vec![GridPoint::new(1, 0).to_world()]
        );

        // 2. Wire passing through a pin at (1, 0) (degree 2, is a pin).
        let pass_edges = vec![
            GridEdge::Horizontal { x: 0, y: 0 },
            GridEdge::Horizontal { x: 1, y: 0 },
        ];
        let pass_pins: HashSet<GridPoint> = [
            GridPoint::new(0, 0),
            GridPoint::new(1, 0),
            GridPoint::new(2, 0),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            compute_junctions(&pass_edges, &pass_pins),
            vec![GridPoint::new(1, 0).to_world()]
        );

        // 3. Corner at (1, 0) (degree 2, NOT a pin) produces no junction.
        let corner_edges = vec![
            GridEdge::Horizontal { x: 0, y: 0 },
            GridEdge::Vertical { x: 1, y: 0 },
        ];
        let corner_pins: HashSet<GridPoint> = [GridPoint::new(0, 0), GridPoint::new(1, 1)]
            .into_iter()
            .collect();
        assert_eq!(
            compute_junctions(&corner_edges, &corner_pins),
            Vec::<WorldPoint>::new()
        );
    }

    #[test]
    fn bounded_grid_floor_and_ceil_reject_finite_out_of_range_values() {
        let too_large = f64::from(MAX_GRID_COORD + 1) * ROUTE_GRID_MM;
        assert_eq!(bounded_grid_floor(too_large), None);
        assert_eq!(bounded_grid_ceil(too_large), None);
        assert_eq!(bounded_grid_floor(-too_large), None);
        assert_eq!(bounded_grid_ceil(-too_large), None);
    }

    #[test]
    fn obstacle_map_pads_body_max_bounds_outward_by_tenth_mm() {
        let body = WorldRect::new(0.0, 0.0, ROUTE_GRID_MM, ROUTE_GRID_MM);
        let unit = UnitScene {
            unit_id: "u_pad".into(),
            component_id: "c_pad".into(),
            refdes: "U1".into(),
            display_refdes: "U1".into(),
            value: "TEST".into(),
            block_name: None,
            assembly_bucket: netloom_core::model::AssemblyBucket::BasicSmd,
            placement: netloom_core::model::UnitPlacement {
                x: 0.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
            bounds: body,
            body_bounds: body,
            graphics: Vec::new(),
            pins: Vec::new(),
            missing_symbol: false,
        };
        let invalid_world = WorldRect::new(f64::NAN, 0.0, 0.0, 0.0);
        let map = ObstacleMap::from_units(&[unit], invalid_world);
        // ceil((1.27 + 0.1) / 1.27) = 2; mutating + to - gives ceil(1.17 / 1.27) = 1.
        assert_eq!(
            map.global_max,
            GridPoint::new(2 + WIDE_WINDOW_MARGIN_CELLS, 2 + WIDE_WINDOW_MARGIN_CELLS)
        );
    }

    #[test]
    fn direct_l_segments_emits_single_segment_for_collinear_endpoints() {
        let horiz = direct_l_segments(GridPoint::new(0, 0), GridPoint::new(5, 0));
        assert_eq!(horiz.len(), 1);
        let vert = direct_l_segments(GridPoint::new(0, 0), GridPoint::new(0, 5));
        assert_eq!(vert.len(), 1);
        let diag = direct_l_segments(GridPoint::new(0, 0), GridPoint::new(5, 3));
        assert_eq!(diag.len(), 2);
    }
}
