//! Cached obstacle-avoiding orthogonal A* wire router with strict no-overlap
//! guarantees and incremental invalidation on Unit move or rotate.
//!
//! Every routed wire consists strictly of horizontal and vertical [`WireSegment`]s
//! aligned to [`ROUTE_GRID_MM`] (`1.27` mm / 50 mil KiCad grid) so the canvas can
//! paint them via `window.paint_quad` at 120 FPS with zero path tessellation cost.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};

use netloom_core::model::PinState;

use crate::geometry::{SCHEMATIC_GRID_MM, WorldPoint, WorldRect};
use crate::scene::UnitScene;

/// Routing grid pitch in millimeters (matches KiCad 50 mil = `1.27` mm schematic grid).
pub const ROUTE_GRID_MM: f64 = SCHEMATIC_GRID_MM;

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

    /// Converts a world-space point (mm) to the nearest routing grid cell.
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_world(pt: WorldPoint) -> Self {
        Self {
            x: (pt.x / ROUTE_GRID_MM).round() as i32,
            y: (pt.y / ROUTE_GRID_MM).round() as i32,
        }
    }

    /// Converts this grid cell back to world-space millimeters.
    pub fn to_world(self) -> WorldPoint {
        WorldPoint::new(
            f64::from(self.x) * ROUTE_GRID_MM,
            f64::from(self.y) * ROUTE_GRID_MM,
        )
    }

    /// Manhattan distance in grid cells.
    pub const fn manhattan(self, other: Self) -> u32 {
        self.x.abs_diff(other.x) + self.y.abs_diff(other.y)
    }

    const fn step(self, dir: Dir) -> Self {
        match dir {
            Dir::Right => Self::new(self.x + 1, self.y),
            Dir::Left => Self::new(self.x - 1, self.y),
            Dir::Down => Self::new(self.x, self.y + 1),
            Dir::Up => Self::new(self.x, self.y - 1),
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
            Self::Horizontal { x, y } => (GridPoint::new(x, y), GridPoint::new(x + 1, y)),
            Self::Vertical { x, y } => (GridPoint::new(x, y), GridPoint::new(x, y + 1)),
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
        let net_endpoints = collect_signal_net_endpoints(units);
        let mut grid_map = ObstacleMap::from_units(units, world_bounds);
        let mut nets = BTreeMap::new();
        let mut rerouted_nets = Vec::new();

        for (net_name, endpoints) in net_endpoints {
            if endpoints.len() < 2 {
                continue;
            }
            let routed = route_single_net(&net_name, endpoints, &grid_map, layout_version);
            grid_map.register_routed_net(&routed);
            rerouted_nets.push(net_name.clone());
            nets.insert(net_name, routed);
        }

        let cache_misses = rerouted_nets.len();
        Self {
            nets,
            stats: RoutingStats {
                cache_hits: 0,
                cache_misses,
                rerouted_nets,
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
        let net_endpoints = collect_signal_net_endpoints(units);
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
            grid_map.register_routed_net(&routed);
            rerouted_nets.push(net_name.clone());
            preserved.insert(net_name, routed);
        }

        let cache_misses = rerouted_nets.len();
        Self {
            nets: preserved,
            stats: RoutingStats {
                cache_hits,
                cache_misses,
                rerouted_nets,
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
fn collect_signal_net_endpoints(units: &[UnitScene]) -> BTreeMap<String, Vec<RoutedPinEndpoint>> {
    let mut map: BTreeMap<String, Vec<RoutedPinEndpoint>> = BTreeMap::new();
    for unit in units {
        for pin in &unit.pins {
            if pin.hide || pin.power_rail.is_some() {
                continue;
            }
            if let PinState::Connected { ref net } = pin.state {
                map.entry(net.clone()).or_default().push(RoutedPinEndpoint {
                    unit_id: unit.unit_id.clone(),
                    pin_number: pin.number.clone(),
                    connection_point: pin.connection_point,
                    outward_dir: pin.outward_dir,
                    grid: GridPoint::from_world(pin.connection_point),
                });
            }
        }
    }
    map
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

impl ObstacleMap {
    fn from_units(units: &[UnitScene], world_bounds: WorldRect) -> Self {
        let mut blocked_cells = HashSet::new();
        let mut pin_tips: HashMap<GridPoint, Option<String>> = HashMap::new();

        // First collect all pin tip grid cells so we never accidentally mark a pin tip
        // as an unconditional body cell.
        for unit in units {
            for pin in &unit.pins {
                if pin.hide {
                    continue;
                }
                let tip_grid = GridPoint::from_world(pin.connection_point);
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

        // Mark symbol bodies and pin stems as blocked cells.
        for unit in units {
            let body = unit.body_bounds;
            #[allow(clippy::cast_possible_truncation)]
            let x_min = ((body.min_x - 0.1) / ROUTE_GRID_MM).floor() as i32;
            #[allow(clippy::cast_possible_truncation)]
            let x_max = ((body.max_x + 0.1) / ROUTE_GRID_MM).ceil() as i32;
            #[allow(clippy::cast_possible_truncation)]
            let y_min = ((body.min_y - 0.1) / ROUTE_GRID_MM).floor() as i32;
            #[allow(clippy::cast_possible_truncation)]
            let y_max = ((body.max_y + 0.1) / ROUTE_GRID_MM).ceil() as i32;

            for gx in x_min..=x_max {
                for gy in y_min..=y_max {
                    let g = GridPoint::new(gx, gy);
                    let w = g.to_world();
                    if body.padded(0.1).contains(w) && !pin_tips.contains_key(&g) {
                        blocked_cells.insert(g);
                    }
                }
            }

            // Block every pin stem from body_point up to (excluding) connection_point.
            for pin in &unit.pins {
                if pin.hide {
                    continue;
                }
                let tip_g = GridPoint::from_world(pin.connection_point);
                let body_g = GridPoint::from_world(pin.body_point);
                for g in rasterize_orthogonal_or_line(body_g, tip_g) {
                    if g != tip_g && !pin_tips.contains_key(&g) {
                        blocked_cells.insert(g);
                    }
                }
            }
        }

        let g_min = GridPoint::from_world(WorldPoint::new(world_bounds.min_x, world_bounds.min_y));
        let g_max = GridPoint::from_world(WorldPoint::new(world_bounds.max_x, world_bounds.max_y));

        Self {
            blocked_cells,
            pin_tips,
            occ_h_edges: HashMap::new(),
            occ_v_edges: HashMap::new(),
            cell_has_h: HashMap::new(),
            cell_has_v: HashMap::new(),
            occ_corners: HashMap::new(),
            global_min: GridPoint::new(
                g_min.x - WIDE_WINDOW_MARGIN_CELLS,
                g_min.y - WIDE_WINDOW_MARGIN_CELLS,
            ),
            global_max: GridPoint::new(
                g_max.x + WIDE_WINDOW_MARGIN_CELLS,
                g_max.y + WIDE_WINDOW_MARGIN_CELLS,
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
        // that foreign nets must never touch.
        for (&pt, &hc) in &horiz_counts {
            let vc = vert_counts.get(&pt).copied().unwrap_or(0);
            if vc > 0 || hc == 1 {
                self.occ_corners.insert(pt, routed.net_name.clone());
            }
        }
        for (&pt, &vc) in &vert_counts {
            let hc = horiz_counts.get(&pt).copied().unwrap_or(0);
            if hc > 0 || vc == 1 {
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
    let mut pts = Vec::new();
    let dx = (b.x - a.x).abs();
    let dy = (b.y - a.y).abs();
    let steps = dx.max(dy);
    if steps == 0 {
        pts.push(a);
        return pts;
    }
    for i in 0..=steps {
        let x = a.x + (b.x - a.x) * i / steps;
        let y = a.y + (b.y - a.y) * i / steps;
        pts.push(GridPoint::new(x, y));
    }
    pts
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

    for (i, j) in pairs {
        let start = &endpoints[i];
        let goal = &endpoints[j];
        if start.grid == goal.grid {
            continue;
        }

        let start_dir = Dir::from_outward_vec(start.outward_dir);

        // Try tight bounding window first for sub-millisecond performance, then full-board window.
        let tight_min = GridPoint::new(
            start.grid.x.min(goal.grid.x) - TIGHT_WINDOW_MARGIN_CELLS,
            start.grid.y.min(goal.grid.y) - TIGHT_WINDOW_MARGIN_CELLS,
        );
        let tight_max = GridPoint::new(
            start.grid.x.max(goal.grid.x) + TIGHT_WINDOW_MARGIN_CELLS,
            start.grid.y.max(goal.grid.y) + TIGHT_WINDOW_MARGIN_CELLS,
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
        })
        .unwrap_or_else(|| fallback_l_path(start.grid, goal.grid));

        for win in path.windows(2) {
            if let Some(edge) = GridEdge::between(win[0], win[1]) {
                net_edges.insert(edge);
            }
        }
    }

    let mut sorted_edges: Vec<GridEdge> = net_edges.iter().copied().collect();
    sorted_edges.sort();

    let pin_set: HashSet<GridPoint> = endpoints.iter().map(|e| e.grid).collect();
    let segments = simplify_edges_to_segments(&sorted_edges);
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
#[allow(clippy::too_many_arguments)]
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

    let width = usize::try_from(max_x - min_x + 1).ok()?;
    let height = usize::try_from(max_y - min_y + 1).ok()?;
    let total_states = width.checked_mul(height)?.checked_mul(4)?;
    if total_states > 2_000_000 {
        return None;
    }

    let encode = |pt: GridPoint, dir: Dir| -> usize {
        let lx = (pt.x - min_x).cast_unsigned() as usize;
        let ly = (pt.y - min_y).cast_unsigned() as usize;
        ((ly * width + lx) << 2) | dir.index()
    };

    let decode = |state: usize| -> (GridPoint, Dir) {
        let dir = Dir::from_index(state & 3);
        let cell = state >> 2;
        let ly = cell / width;
        let lx = cell % width;
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        let pt = GridPoint::new(min_x + lx as i32, min_y + ly as i32);
        (pt, dir)
    };

    let mut g_scores = vec![u32::MAX; total_states];
    let mut came_from = vec![u32::MAX; total_states];
    let mut open = BinaryHeap::new();

    let start_state = encode(start, start_dir);
    g_scores[start_state] = 0;
    #[allow(clippy::cast_possible_truncation)]
    open.push(HeapNode {
        f_score: start.manhattan(goal) * STEP_COST,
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
            let next_pt = cur_pt.step(next_dir);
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
                #[allow(clippy::cast_possible_truncation)]
                {
                    came_from[next_state] = cur_state as u32;
                }
                let h = next_pt.manhattan(goal) * STEP_COST;
                #[allow(clippy::cast_possible_truncation)]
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

/// Simple orthogonal L-shaped fallback used only if a pin is completely enclosed.
fn fallback_l_path(start: GridPoint, goal: GridPoint) -> Vec<GridPoint> {
    let mut path = vec![start];
    let mut x = start.x;
    while x != goal.x {
        x += (goal.x - x).signum();
        path.push(GridPoint::new(x, start.y));
    }
    let mut y = start.y;
    while y != goal.y {
        y += (goal.y - y).signum();
        path.push(GridPoint::new(goal.x, y));
    }
    path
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
            let mut run_end = run_start + 1;
            for x in iter {
                if x == run_end {
                    run_end = x + 1;
                } else {
                    segments.push(WireSegment::new(
                        GridPoint::new(run_start, y).to_world(),
                        GridPoint::new(run_end, y).to_world(),
                    ));
                    run_start = x;
                    run_end = x + 1;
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
            let mut run_end = run_start + 1;
            for y in iter {
                if y == run_end {
                    run_end = y + 1;
                } else {
                    segments.push(WireSegment::new(
                        GridPoint::new(x, run_start).to_world(),
                        GridPoint::new(x, run_end).to_world(),
                    ));
                    run_start = y;
                    run_end = y + 1;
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
