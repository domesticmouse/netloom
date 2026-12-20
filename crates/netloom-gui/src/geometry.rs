//! Pure-Rust KiCad 10 `.kicad_sym` coordinate math, arc/bezier tessellation,
//! and deterministic Unit/Pin world transforms.
//!
//! ## Coordinate Systems
//!
//! - **KiCad symbol local space** (`netloom_core::symbol::Point`): millimeters, **Y-up**
//!   (`+Y` is up). Pin `at` is the outer connection tip, and pin `angle` points from the
//!   connection tip *into* the symbol body (`0°` = right, `90°` = up, `180°` = left, `270°` = down).
//! - **Schematic world space** (`WorldPoint`): millimeters, **Y-down** (`+X` right, `+Y` down),
//!   matching KiCad `.kicad_sch` sheet coordinates and screen rendering.
//!
//! Every graphic primitive and every Pin transforms through [`transform_local_point`],
//! guaranteeing exact alignment across rotations and mirroring with zero floating-point drift
//! on 90-degree increments.

use std::f64::consts::{PI, TAU};

use netloom_core::model::UnitPlacement;
use netloom_core::symbol::{Point, SymbolDefinition, SymbolGraphic, SymbolPin};

/// Default KiCad schematic snap grid in millimeters (50 mil = 1.27 mm).
pub const SCHEMATIC_GRID_MM: f64 = 1.27;

/// Minimum half-extent (mm) around a Unit's bounds so body-less power units remain easy to grab.
const MIN_UNIT_HALF_EXTENT_MM: f64 = 2.54;

/// A 2D point in Y-down schematic world space (millimeters).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldPoint {
    /// Horizontal world coordinate in millimeters (`+X` right).
    pub x: f64,
    /// Vertical world coordinate in millimeters (`+Y` down).
    pub y: f64,
}

impl WorldPoint {
    /// Creates a new world-space point.
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Euclidean distance to another world point.
    pub fn distance_to(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    /// Returns `true` if both `x` and `y` are finite numbers.
    pub const fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// An axis-aligned bounding box in Y-down schematic world space (millimeters).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldRect {
    /// Minimum X coordinate (left edge).
    pub min_x: f64,
    /// Minimum Y coordinate (top edge).
    pub min_y: f64,
    /// Maximum X coordinate (right edge).
    pub max_x: f64,
    /// Maximum Y coordinate (bottom edge).
    pub max_y: f64,
}

impl WorldRect {
    /// Creates a bounding box from explicit edges.
    pub const fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    /// Creates a degenerate bounding box containing a single point.
    pub const fn from_point(pt: WorldPoint) -> Self {
        Self::new(pt.x, pt.y, pt.x, pt.y)
    }

    /// Creates a normalized bounding box from two arbitrary corners.
    pub const fn from_corners(a: WorldPoint, b: WorldPoint) -> Self {
        Self {
            min_x: a.x.min(b.x),
            min_y: a.y.min(b.y),
            max_x: a.x.max(b.x),
            max_y: a.y.max(b.y),
        }
    }

    /// Expands this rectangle in place to include `pt`.
    pub fn expand_point(&mut self, pt: WorldPoint) {
        self.min_x = self.min_x.min(pt.x);
        self.min_y = self.min_y.min(pt.y);
        self.max_x = self.max_x.max(pt.x);
        self.max_y = self.max_y.max(pt.y);
    }

    /// Expands this rectangle in place to include `other`.
    pub fn expand_rect(&mut self, other: Self) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
    }

    /// Returns a copy expanded uniformly on all sides by `margin` mm.
    #[must_use]
    pub fn padded(self, margin: f64) -> Self {
        Self::new(
            self.min_x - margin,
            self.min_y - margin,
            self.max_x + margin,
            self.max_y + margin,
        )
    }

    /// Width of the rectangle in millimeters.
    pub fn width(self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    /// Returns `true` if all four edges are finite and `min_x <= max_x && min_y <= max_y`.
    ///
    /// Degenerate zero-width or zero-height rectangles (`min == max`) are valid (e.g., single-Pin focus).
    pub const fn is_valid(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
            && self.min_x <= self.max_x
            && self.min_y <= self.max_y
    }

    /// Height of the rectangle in millimeters.
    pub fn height(self) -> f64 {
        (self.max_y - self.min_y).max(0.0)
    }

    /// Center point of the rectangle.
    pub fn center(self) -> WorldPoint {
        WorldPoint::new(
            f64::midpoint(self.min_x, self.max_x),
            f64::midpoint(self.min_y, self.max_y),
        )
    }

    /// Returns `true` if `pt` lies inside or on the boundary of this rectangle.
    pub fn contains(self, pt: WorldPoint) -> bool {
        pt.x >= self.min_x && pt.x <= self.max_x && pt.y >= self.min_y && pt.y <= self.max_y
    }

    /// Returns `true` if this rectangle overlaps `other`.
    pub fn intersects(self, other: Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }
}

/// Normalizes an integer degree angle into `[0, 360)`.
pub const fn normalize_rotation_deg(deg: i32) -> i32 {
    deg.rem_euclid(360)
}

/// Advances a Unit's rotation by one 90-degree counter-clockwise KiCad step (`R` key).
pub const fn rotate_step_90(deg: i32) -> i32 {
    normalize_rotation_deg(deg + 90)
}

/// Snaps a scalar coordinate in millimeters to the nearest multiple of `grid_mm`.
pub fn snap_to_grid(value: f64, grid_mm: f64) -> f64 {
    if grid_mm <= 0.0 {
        return value;
    }
    let snapped = (value / grid_mm).round() * grid_mm;
    // Normalize -0.0 to +0.0 for deterministic YAML serialization.
    if snapped == 0.0 { 0.0 } else { snapped }
}

/// Computes `(cos, sin)` for an angle in degrees, using exact integer values on 90° multiples.
fn exact_cos_sin_deg(deg: f64) -> (f64, f64) {
    let norm = deg.rem_euclid(360.0);
    if norm.abs() < 1e-6 || (norm - 360.0).abs() < 1e-6 {
        (1.0, 0.0)
    } else if (norm - 90.0).abs() < 1e-6 {
        (0.0, 1.0)
    } else if (norm - 180.0).abs() < 1e-6 {
        (-1.0, 0.0)
    } else if (norm - 270.0).abs() < 1e-6 {
        (0.0, -1.0)
    } else {
        let rad = norm.to_radians();
        (rad.cos(), rad.sin())
    }
}

/// Transforms a KiCad symbol local point (Y-up) into schematic world space (Y-down).
///
/// Order of operations:
/// 1. Mirror in local space (`mirror_x` negates X, `mirror_y` negates Y).
/// 2. Rotate counter-clockwise in local Y-up space by `placement.rotation_deg`.
/// 3. Convert Y-up to Y-down and translate by `(placement.x, placement.y)`.
pub fn transform_local_point(local: Point, placement: UnitPlacement) -> WorldPoint {
    let mx = if placement.mirror_x {
        -local.x
    } else {
        local.x
    };
    let my = if placement.mirror_y {
        -local.y
    } else {
        local.y
    };

    let rot = normalize_rotation_deg(placement.rotation_deg);
    let (rx, ry) = match rot {
        0 => (mx, my),
        90 => (-my, mx),
        180 => (-mx, -my),
        270 => (my, -mx),
        other => {
            let rad = f64::from(other).to_radians();
            let (sin, cos) = rad.sin_cos();
            (mx * cos - my * sin, mx * sin + my * cos)
        }
    };

    WorldPoint::new(placement.x + rx, placement.y - ry)
}

/// Transforms a local Y-up direction vector `(dx, dy)` into a world Y-down direction vector.
pub fn transform_local_vector(dx: f64, dy: f64, placement: UnitPlacement) -> (f64, f64) {
    let mx = if placement.mirror_x { -dx } else { dx };
    let my = if placement.mirror_y { -dy } else { dy };

    let rot = normalize_rotation_deg(placement.rotation_deg);
    let (rx, ry) = match rot {
        0 => (mx, my),
        90 => (-my, mx),
        180 => (-mx, -my),
        270 => (my, -mx),
        other => {
            let rad = f64::from(other).to_radians();
            let (sin, cos) = rad.sin_cos();
            (mx * cos - my * sin, mx * sin + my * cos)
        }
    };

    (rx, -ry)
}

/// Computes the body-side endpoint of a `SymbolPin` in KiCad symbol local space (Y-up).
///
/// In KiCad `.kicad_sym`, `pin.at` is the outer connection tip and `pin.angle` points
/// toward the symbol body over `pin.length`.
pub fn pin_body_endpoint_local(pin: &SymbolPin) -> Point {
    let (cos, sin) = exact_cos_sin_deg(pin.angle);
    Point {
        x: pin.at.x + pin.length * cos,
        y: pin.at.y + pin.length * sin,
    }
}

/// Transformed world-space geometry for a single `SymbolPin`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformedPin {
    /// Outer electrical connection point in world space (where wires / rail symbols attach).
    pub connection_point: WorldPoint,
    /// Inner body-side endpoint of the pin stem in world space.
    pub body_point: WorldPoint,
    /// Unit vector pointing **inward** from `connection_point` toward `body_point` (Y-down).
    pub inward_dir: (f64, f64),
    /// Unit vector pointing **outward** from `body_point` away from the symbol (Y-down).
    pub outward_dir: (f64, f64),
}

/// Computes deterministic world-space endpoints and unit directions for `pin` under `placement`.
pub fn transform_pin(pin: &SymbolPin, placement: UnitPlacement) -> TransformedPin {
    let connection_point = transform_local_point(pin.at, placement);
    let body_local = pin_body_endpoint_local(pin);
    let body_point = transform_local_point(body_local, placement);

    let (cos, sin) = exact_cos_sin_deg(pin.angle);
    let (ix, iy) = transform_local_vector(cos, sin, placement);
    let len = ix.hypot(iy);
    let inward_dir = if len > 1e-9 {
        (ix / len, iy / len)
    } else {
        (1.0, 0.0)
    };
    let outward_dir = (-inward_dir.0, -inward_dir.1);

    TransformedPin {
        connection_point,
        body_point,
        inward_dir,
        outward_dir,
    }
}

/// Tessellates a KiCad 3-point circular arc (`start`, `mid`, `end`) in local space.
///
/// Falls back cleanly to a 2-segment polyline `[start, mid, end]` if the three points are
/// collinear or degenerate.
pub fn tessellate_arc_local(start: Point, mid: Point, end: Point, segments: usize) -> Vec<Point> {
    let steps = segments.max(4);

    // Solve circumcenter of triangle (start, mid, end).
    let ax = start.x;
    let ay = start.y;
    let bx = mid.x;
    let by = mid.y;
    let cx = end.x;
    let cy = end.y;

    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1e-9 {
        return vec![start, mid, end];
    }

    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;

    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;

    let radius = (ax - ux).hypot(ay - uy);
    if !radius.is_finite() || radius < 1e-9 {
        return vec![start, mid, end];
    }

    let a_start = (ay - uy).atan2(ax - ux);
    let a_mid = (by - uy).atan2(bx - ux);
    let a_end = (cy - uy).atan2(cx - ux);

    // Normalize CCW deltas from a_start into [0, TAU).
    let ccw_mid = (a_mid - a_start).rem_euclid(TAU);
    let ccw_end = (a_end - a_start).rem_euclid(TAU);

    let sweep = if ccw_mid <= ccw_end {
        ccw_end
    } else {
        ccw_end - TAU
    };

    let mut out = Vec::with_capacity(steps + 1);
    #[expect(
        clippy::cast_precision_loss,
        reason = "coordinate/index values fit well within f64/f32 mantissa precision"
    )]
    let denom = steps as f64;
    for i in 0..=steps {
        #[expect(
            clippy::cast_precision_loss,
            reason = "coordinate/index values fit well within f64/f32 mantissa precision"
        )]
        let t = (i as f64) / denom;
        let angle = a_start + sweep * t;
        out.push(Point {
            x: ux + radius * angle.cos(),
            y: uy + radius * angle.sin(),
        });
    }
    out
}

/// Tessellates a circle in local space into a closed polygon of `segments + 1` points.
pub fn tessellate_circle_local(center: Point, radius: f64, segments: usize) -> Vec<Point> {
    let steps = segments.max(12);
    let mut out = Vec::with_capacity(steps + 1);
    #[expect(
        clippy::cast_precision_loss,
        reason = "coordinate/index values fit well within f64/f32 mantissa precision"
    )]
    let denom = steps as f64;
    for i in 0..=steps {
        #[expect(
            clippy::cast_precision_loss,
            reason = "coordinate/index values fit well within f64/f32 mantissa precision"
        )]
        let angle = TAU * (i as f64) / denom;
        out.push(Point {
            x: center.x + radius * angle.cos(),
            y: center.y + radius * angle.sin(),
        });
    }
    out
}

/// Tessellates a Bezier curve in local space using de Casteljau's algorithm.
pub fn tessellate_bezier_local(control_points: &[Point], segments: usize) -> Vec<Point> {
    if control_points.len() <= 2 {
        return control_points.to_vec();
    }
    let steps = segments.max(8);
    let mut out = Vec::with_capacity(steps + 1);
    let mut scratch = Vec::with_capacity(control_points.len());
    #[expect(
        clippy::cast_precision_loss,
        reason = "coordinate/index values fit well within f64/f32 mantissa precision"
    )]
    let denom = steps as f64;

    for i in 0..=steps {
        #[expect(
            clippy::cast_precision_loss,
            reason = "coordinate/index values fit well within f64/f32 mantissa precision"
        )]
        let t = (i as f64) / denom;
        scratch.clear();
        scratch.extend_from_slice(control_points);
        let mut n = scratch.len();
        while n > 1 {
            for j in 0..(n - 1) {
                scratch[j] = Point {
                    x: scratch[j].x + (scratch[j + 1].x - scratch[j].x) * t,
                    y: scratch[j].y + (scratch[j + 1].y - scratch[j].y) * t,
                };
            }
            n -= 1;
        }
        out.push(scratch[0]);
    }
    out
}

/// Computes the world-space bounding box for a Unit's symbol graphics and pins.
///
/// Guarantees a minimum clickable area around `placement` even for body-less power units
/// (e.g., `TL074` Unit 5) or missing symbol definitions.
pub fn compute_unit_world_bounds(
    def: Option<&SymbolDefinition>,
    unit_number: u32,
    placement: UnitPlacement,
) -> WorldRect {
    let origin = WorldPoint::new(placement.x, placement.y);
    let mut bounds: Option<WorldRect> = None;

    let mut include = |pt: WorldPoint| match &mut bounds {
        Some(rect) => rect.expand_point(pt),
        None => bounds = Some(WorldRect::from_point(pt)),
    };

    if let Some(def) = def {
        let mut include_graphic = |g: &SymbolGraphic| match g {
            SymbolGraphic::Polyline { points, .. } | SymbolGraphic::Bezier { points, .. } => {
                for &pt in points {
                    include(transform_local_point(pt, placement));
                }
            }
            SymbolGraphic::Rectangle { start, end, .. } => {
                include(transform_local_point(*start, placement));
                include(transform_local_point(*end, placement));
                include(transform_local_point(
                    Point {
                        x: start.x,
                        y: end.y,
                    },
                    placement,
                ));
                include(transform_local_point(
                    Point {
                        x: end.x,
                        y: start.y,
                    },
                    placement,
                ));
            }
            SymbolGraphic::Circle { center, radius, .. } => {
                let c = transform_local_point(*center, placement);
                include(WorldPoint::new(c.x - radius, c.y - radius));
                include(WorldPoint::new(c.x + radius, c.y + radius));
            }
            SymbolGraphic::Arc {
                start, mid, end, ..
            } => {
                for pt in tessellate_arc_local(*start, *mid, *end, 12) {
                    include(transform_local_point(pt, placement));
                }
            }
            SymbolGraphic::Text { at, .. } => {
                include(transform_local_point(*at, placement));
            }
        };

        for g in &def.shared_graphics {
            include_graphic(g);
        }

        if let Some(sym_unit) = def.units.get(&unit_number) {
            for g in &sym_unit.graphics {
                include_graphic(g);
            }
            for pin in def.unit_pins(unit_number) {
                let tp = transform_pin(pin, placement);
                include(tp.connection_point);
                include(tp.body_point);
            }
        }
    }

    let mut rect = bounds.unwrap_or_else(|| {
        WorldRect::new(
            origin.x - MIN_UNIT_HALF_EXTENT_MM,
            origin.y - MIN_UNIT_HALF_EXTENT_MM,
            origin.x + MIN_UNIT_HALF_EXTENT_MM,
            origin.y + MIN_UNIT_HALF_EXTENT_MM,
        )
    });

    // Ensure narrow symbols (e.g., vertical 2-pin power units) remain easy to click/select.
    if rect.width() < MIN_UNIT_HALF_EXTENT_MM * 2.0 {
        let cx = rect.center().x;
        rect.min_x = cx - MIN_UNIT_HALF_EXTENT_MM;
        rect.max_x = cx + MIN_UNIT_HALF_EXTENT_MM;
    }
    if rect.height() < MIN_UNIT_HALF_EXTENT_MM * 2.0 {
        let cy = rect.center().y;
        rect.min_y = cy - MIN_UNIT_HALF_EXTENT_MM;
        rect.max_y = cy + MIN_UNIT_HALF_EXTENT_MM;
    }

    rect
}

/// Helper for computing the signed angle in radians of a 2D vector, kept for arc diagnostics.
pub fn angle_between_deg(a: (f64, f64), b: (f64, f64)) -> f64 {
    let dot = a.0 * b.0 + a.1 * b.1;
    let det = a.0 * b.1 - a.1 * b.0;
    det.atan2(dot) * 180.0 / PI
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use netloom_core::model::PinElectricalType;
    use netloom_core::symbol::{FillType, PinGraphicStyle, Stroke, SymbolUnit};

    use super::*;

    fn assert_near(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected}, got {actual} (diff = {})",
            (actual - expected).abs()
        );
    }

    fn assert_point_near(actual: Point, expected: Point, tol: f64) {
        assert_near(actual.x, expected.x, tol);
        assert_near(actual.y, expected.y, tol);
    }

    fn assert_world_near(actual: WorldPoint, expected: WorldPoint, tol: f64) {
        assert_near(actual.x, expected.x, tol);
        assert_near(actual.y, expected.y, tol);
    }

    fn make_placement(
        x: f64,
        y: f64,
        rotation_deg: i32,
        mirror_x: bool,
        mirror_y: bool,
    ) -> UnitPlacement {
        UnitPlacement {
            x,
            y,
            rotation_deg,
            mirror_x,
            mirror_y,
        }
    }

    fn make_pin(at: Point, angle: f64, length: f64) -> SymbolPin {
        SymbolPin {
            number: "1".to_owned(),
            name: "P1".to_owned(),
            electrical_type: PinElectricalType::Passive,
            graphic_style: PinGraphicStyle::default(),
            at,
            angle,
            length,
            hide: false,
        }
    }

    fn make_symbol(
        shared_graphics: Vec<SymbolGraphic>,
        unit_graphics: Vec<SymbolGraphic>,
        pins: Vec<SymbolPin>,
    ) -> SymbolDefinition {
        let mut units = BTreeMap::new();
        units.insert(
            1,
            SymbolUnit {
                unit_number: 1,
                body_style: 1,
                graphics: unit_graphics,
                pins,
            },
        );
        SymbolDefinition {
            symbol_id: "Test:Sym".to_owned(),
            power_scope: None,
            in_bom: true,
            on_board: true,
            pin_names_offset: None,
            pin_names_hide: false,
            pin_numbers_hide: false,
            properties: BTreeMap::new(),
            shared_graphics,
            shared_pins: Vec::new(),
            units,
        }
    }

    #[test]
    fn exact_cos_sin_deg_cardinals_thresholds_and_general() {
        // Exact cardinal angles must return bit-exact (cos, sin) without trig drift.
        assert_eq!(exact_cos_sin_deg(0.0), (1.0, 0.0));
        assert_eq!(exact_cos_sin_deg(90.0), (0.0, 1.0));
        assert_eq!(exact_cos_sin_deg(180.0), (-1.0, 0.0));
        assert_eq!(exact_cos_sin_deg(270.0), (0.0, -1.0));

        // Within 1e-6 of each cardinal (including wrap-around near 360°) snaps to exact values.
        assert_eq!(exact_cos_sin_deg(5e-7), (1.0, 0.0));
        assert_eq!(exact_cos_sin_deg(360.0 - 5e-7), (1.0, 0.0));
        assert_eq!(exact_cos_sin_deg(90.0 + 5e-7), (0.0, 1.0));
        assert_eq!(exact_cos_sin_deg(180.0 + 5e-7), (-1.0, 0.0));
        assert_eq!(exact_cos_sin_deg(270.0 + 5e-7), (0.0, -1.0));

        // Exact boundary 1e-6 must NOT snap to (1.0, 0.0) (uses strict `< 1e-6`).
        let (c_edge, s_edge) = exact_cos_sin_deg(1e-6);
        assert_ne!(s_edge, 0.0);
        assert_near(c_edge, 1e-6_f64.to_radians().cos(), 1e-15);
        assert_near(s_edge, 1e-6_f64.to_radians().sin(), 1e-15);

        // Non-cardinal angle falls through to standard trigonometry.
        let (c45, s45) = exact_cos_sin_deg(45.0);
        let expected = 45.0_f64.to_radians();
        assert_near(c45, expected.cos(), 1e-15);
        assert_near(s45, expected.sin(), 1e-15);
    }

    #[test]
    fn transform_local_point_mirrors_cardinal_and_arbitrary_rotations() {
        let local = Point { x: 3.0, y: 5.0 };

        // Mirror X and mirror Y independently.
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 0, true, false)),
            WorldPoint::new(7.0, 15.0),
            1e-12,
        );
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 0, false, true)),
            WorldPoint::new(13.0, 25.0),
            1e-12,
        );

        // All four cardinal rotations with non-zero placement and asymmetric local point.
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 0, false, false)),
            WorldPoint::new(13.0, 15.0),
            1e-12,
        );
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 90, false, false)),
            WorldPoint::new(5.0, 17.0),
            1e-12,
        );
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 180, false, false)),
            WorldPoint::new(7.0, 25.0),
            1e-12,
        );
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 270, false, false)),
            WorldPoint::new(15.0, 23.0),
            1e-12,
        );

        // Non-cardinal rotation (30°): sin = 0.5, cos = sqrt(3)/2.
        let (sin30, cos30) = 30.0_f64.to_radians().sin_cos();
        let rx = 3.0 * cos30 - 5.0 * sin30;
        let ry = 3.0 * sin30 + 5.0 * cos30;
        assert_world_near(
            transform_local_point(local, make_placement(10.0, 20.0, 30, false, false)),
            WorldPoint::new(10.0 + rx, 20.0 - ry),
            1e-12,
        );
    }

    #[test]
    fn transform_local_vector_mirrors_cardinal_and_arbitrary_rotations() {
        assert_eq!(
            transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 0, true, false)),
            (-3.0, -5.0)
        );
        assert_eq!(
            transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 0, false, true)),
            (3.0, 5.0)
        );
        assert_eq!(
            transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 0, false, false)),
            (3.0, -5.0)
        );
        assert_eq!(
            transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 90, false, false)),
            (-5.0, -3.0)
        );
        assert_eq!(
            transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 180, false, false)),
            (-3.0, 5.0)
        );
        assert_eq!(
            transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 270, false, false)),
            (5.0, 3.0)
        );

        // Non-cardinal rotation (30°).
        let (vx, vy) = transform_local_vector(3.0, 5.0, make_placement(0.0, 0.0, 30, false, false));
        let (sin30, cos30) = 30.0_f64.to_radians().sin_cos();
        assert_near(vx, 3.0 * cos30 - 5.0 * sin30, 1e-12);
        assert_near(vy, -(3.0 * sin30 + 5.0 * cos30), 1e-12);
    }

    #[test]
    fn transform_pin_vertical_outward_and_unit_normalization() {
        // Vertical pin (90° local = -Y world) verifies outward_dir negates both components.
        let pin_up = make_pin(Point { x: 2.0, y: -3.0 }, 90.0, 2.54);
        let tp = transform_pin(&pin_up, make_placement(10.0, 20.0, 0, false, false));
        assert_eq!(tp.inward_dir, (0.0, -1.0));
        assert_eq!(tp.outward_dir, (-0.0, 1.0));
        assert_near(tp.outward_dir.1, 1.0, 1e-15);

        // Non-cardinal angle + rotation where hypot(ix, iy) != 1.0 verifies division by `len`
        // (not multiplication) for both inward_dir components.
        let pin_tilt = make_pin(Point { x: 0.0, y: 0.0 }, 1.0, 2.54);
        let placement = make_placement(0.0, 0.0, 4, false, false);
        let (cos, sin) = exact_cos_sin_deg(1.0);
        let (ix, iy) = transform_local_vector(cos, sin, placement);
        let len = ix.hypot(iy);
        assert_ne!(ix / len, ix * len);
        assert_ne!(iy / len, iy * len);

        let tp_tilt = transform_pin(&pin_tilt, placement);
        assert_eq!(tp_tilt.inward_dir.0, ix / len);
        assert_eq!(tp_tilt.inward_dir.1, iy / len);
    }

    #[test]
    fn tessellate_arc_local_off_center_ccw_and_cw() {
        let center = Point { x: 3.0, y: -4.0 };
        let radius = 5.0;
        let pt_at = |deg: f64| {
            let rad = deg.to_radians();
            Point {
                x: center.x + radius * rad.cos(),
                y: center.y + radius * rad.sin(),
            }
        };

        let p_start = pt_at(25.0);
        let p_mid = pt_at(95.0);
        let p_end = pt_at(170.0);

        // CCW arc from 25° through 95° to 170° (midpoint at 97.5°).
        let ccw = tessellate_arc_local(p_start, p_mid, p_end, 8);
        assert_eq!(ccw.len(), 9);
        assert_point_near(ccw[0], p_start, 1e-9);
        assert_point_near(ccw[8], p_end, 1e-9);
        assert_point_near(ccw[4], pt_at(97.5), 1e-9);
        for &pt in &ccw {
            assert_near((pt.x - center.x).hypot(pt.y - center.y), radius, 1e-9);
        }

        // CW arc from 170° through 95° to 25° (exercises `ccw_end - TAU` branch).
        let cw = tessellate_arc_local(p_end, p_mid, p_start, 8);
        assert_eq!(cw.len(), 9);
        assert_point_near(cw[0], p_end, 1e-9);
        assert_point_near(cw[1], pt_at(170.0 - 145.0 / 8.0), 1e-9);
        assert_point_near(cw[8], p_start, 1e-9);
        assert_point_near(cw[4], pt_at(97.5), 1e-9);
        for &pt in &cw {
            assert_near((pt.x - center.x).hypot(pt.y - center.y), radius, 1e-9);
        }

        // Short CCW arc (100° -> 110° -> 120°) verifies `a_mid` center offset and `a_mid - a_start`.
        let short_ccw = tessellate_arc_local(pt_at(100.0), pt_at(110.0), pt_at(120.0), 8);
        assert_eq!(short_ccw.len(), 9);
        assert_point_near(short_ccw[4], pt_at(110.0), 1e-9);
    }

    #[test]
    fn tessellate_arc_local_degenerate_boundaries_and_overflow() {
        // Near-collinear with 0 < |d| < 1e-9 falls back to [start, mid, end].
        let s = Point { x: 0.0, y: 0.0 };
        let m = Point { x: 1.0, y: 1e-10 };
        let e = Point { x: 2.0, y: 0.0 };
        assert_eq!(tessellate_arc_local(s, m, e, 8), vec![s, m, e]);

        // Exact boundary |d| == 1e-9 (d = 2 * (1 * 5e-10) = 1e-9) must tessellate (strict `<`).
        let b_s = Point { x: 0.0, y: 0.0 };
        let b_m = Point { x: 1.0, y: 0.0 };
        let b_e = Point { x: 0.0, y: 5e-10 };
        let boundary = tessellate_arc_local(b_s, b_m, b_e, 4);
        assert_eq!(boundary.len(), 5);

        // Overflowing coordinates yield non-finite circumradius and must fall back cleanly.
        let h_s = Point { x: 1e200, y: 0.0 };
        let h_m = Point { x: 0.0, y: 1e200 };
        let h_e = Point { x: -1e200, y: 0.0 };
        assert_eq!(tessellate_arc_local(h_s, h_m, h_e, 8), vec![h_s, h_m, h_e]);
    }

    #[test]
    fn tessellate_arc_local_zero_radius_after_cancellation_falls_back() {
        // Power-of-two coordinates where |d| = 2^-28 >= 1e-9 passes the collinearity check,
        // while b^2 == c^2 rounds to M^2 + 2*M*dx in f64 so (ux, uy) == start and radius == 0.0.
        let m = f64::from(1_u32 << 20);
        let dx = 2.0_f64.powi(-10);
        let dy = 2.0_f64.powi(-20);
        let start = Point { x: m, y: 0.0 };
        let mid = Point { x: m + dx, y: dy };
        let end = Point { x: m + dx, y: -dy };
        assert_eq!(
            tessellate_arc_local(start, mid, end, 4),
            vec![start, mid, end]
        );
    }

    #[test]
    fn tessellate_circle_local_off_center_coordinates() {
        let center = Point { x: 3.0, y: -5.0 };
        let radius = 2.5;
        let pts = tessellate_circle_local(center, radius, 16);
        assert_eq!(pts.len(), 17);
        assert_point_near(pts[0], Point { x: 5.5, y: -5.0 }, 1e-12);
        assert_point_near(pts[4], Point { x: 3.0, y: -2.5 }, 1e-12);
        let step_angle = TAU / 16.0;
        assert_point_near(
            pts[1],
            Point {
                x: center.x + radius * step_angle.cos(),
                y: center.y + radius * step_angle.sin(),
            },
            1e-12,
        );
    }

    #[test]
    fn tessellate_bezier_local_cubic_analytical_points() {
        let ctrl = [
            Point { x: 1.0, y: 2.0 },
            Point { x: 2.0, y: 6.0 },
            Point { x: 5.0, y: 8.0 },
            Point { x: 7.0, y: 3.0 },
        ];
        let pts = tessellate_bezier_local(&ctrl, 8);
        assert_eq!(pts.len(), 9);
        assert_point_near(pts[0], ctrl[0], 1e-12);
        assert_point_near(pts[8], ctrl[3], 1e-12);

        // Analytical cubic Bezier at t = 0.25 (index 2) and t = 0.5 (index 4).
        let eval = |t: f64| {
            let u = 1.0 - t;
            let b0 = u * u * u;
            let b1 = 3.0 * u * u * t;
            let b2 = 3.0 * u * t * t;
            let b3 = t * t * t;
            Point {
                x: b0 * ctrl[0].x + b1 * ctrl[1].x + b2 * ctrl[2].x + b3 * ctrl[3].x,
                y: b0 * ctrl[0].y + b1 * ctrl[1].y + b2 * ctrl[2].y + b3 * ctrl[3].y,
            }
        };
        assert_point_near(pts[2], eval(0.25), 1e-12);
        assert_point_near(pts[4], eval(0.5), 1e-12);
    }

    #[test]
    fn compute_unit_world_bounds_circle_fallback_and_min_extents() {
        let placement = make_placement(10.0, 20.0, 0, false, false);

        // Missing SymbolDefinition falls back to origin +/- MIN_UNIT_HALF_EXTENT_MM.
        let fallback = compute_unit_world_bounds(None, 1, placement);
        assert_near(fallback.min_x, 10.0 - MIN_UNIT_HALF_EXTENT_MM, 1e-12);
        assert_near(fallback.min_y, 20.0 - MIN_UNIT_HALF_EXTENT_MM, 1e-12);
        assert_near(fallback.max_x, 10.0 + MIN_UNIT_HALF_EXTENT_MM, 1e-12);
        assert_near(fallback.max_y, 20.0 + MIN_UNIT_HALF_EXTENT_MM, 1e-12);

        // Circle graphic larger than minimum extent verifies exact +/- radius bounds.
        let circle_sym = make_symbol(
            vec![SymbolGraphic::Circle {
                center: Point { x: 2.0, y: -3.0 },
                radius: 4.0,
                stroke: Stroke::default(),
                fill: FillType::None,
            }],
            vec![],
            vec![],
        );
        let circle_rect = compute_unit_world_bounds(Some(&circle_sym), 1, placement);
        assert_near(circle_rect.min_x, 8.0, 1e-12);
        assert_near(circle_rect.min_y, 19.0, 1e-12);
        assert_near(circle_rect.max_x, 16.0, 1e-12);
        assert_near(circle_rect.max_y, 27.0, 1e-12);

        // Narrow symbol (width 4.8 < 5.08, > 4.54 and > 1.27; height 10.0) expands width only.
        let narrow_sym = make_symbol(
            vec![SymbolGraphic::Rectangle {
                start: Point { x: -2.4, y: -5.0 },
                end: Point { x: 2.4, y: 5.0 },
                stroke: Stroke::default(),
                fill: FillType::None,
            }],
            vec![],
            vec![],
        );
        let narrow_rect = compute_unit_world_bounds(Some(&narrow_sym), 1, placement);
        assert_near(narrow_rect.min_x, 10.0 - MIN_UNIT_HALF_EXTENT_MM, 1e-12);
        assert_near(narrow_rect.max_x, 10.0 + MIN_UNIT_HALF_EXTENT_MM, 1e-12);
        assert_near(narrow_rect.min_y, 15.0, 1e-12);
        assert_near(narrow_rect.max_y, 25.0, 1e-12);

        // Short symbol (height 4.8 < 5.08, > 4.54 and > 1.27; width 10.0) expands height only.
        let short_sym = make_symbol(
            vec![SymbolGraphic::Rectangle {
                start: Point { x: -5.0, y: -2.4 },
                end: Point { x: 5.0, y: 2.4 },
                stroke: Stroke::default(),
                fill: FillType::None,
            }],
            vec![],
            vec![],
        );
        let short_rect = compute_unit_world_bounds(Some(&short_sym), 1, placement);
        assert_near(short_rect.min_x, 5.0, 1e-12);
        assert_near(short_rect.max_x, 15.0, 1e-12);
        assert_near(short_rect.min_y, 20.0 - MIN_UNIT_HALF_EXTENT_MM, 1e-12);
        assert_near(short_rect.max_y, 20.0 + MIN_UNIT_HALF_EXTENT_MM, 1e-12);
    }

    #[test]
    fn compute_unit_world_bounds_exact_min_extent_preserves_edges() {
        // Width and height both equal exact MIN_UNIT_HALF_EXTENT_MM * 2.0 (5.08):
        // strict `<` must preserve the original edges bit-for-bit rather than recomputing
        // `center ± MIN_UNIT_HALF_EXTENT_MM`, which drifts by 1 ULP for 0.1..=5.18.
        let exact_sym = make_symbol(
            vec![SymbolGraphic::Rectangle {
                start: Point { x: 0.1, y: -5.18 },
                end: Point { x: 5.18, y: -0.1 },
                stroke: Stroke::default(),
                fill: FillType::None,
            }],
            vec![],
            vec![],
        );
        let rect = compute_unit_world_bounds(
            Some(&exact_sym),
            1,
            make_placement(0.0, 0.0, 0, false, false),
        );
        assert_eq!(rect.width(), MIN_UNIT_HALF_EXTENT_MM * 2.0);
        assert_eq!(rect.height(), MIN_UNIT_HALF_EXTENT_MM * 2.0);
        assert_eq!(rect.min_x, 0.1);
        assert_eq!(rect.max_x, 5.18);
        assert_eq!(rect.min_y, 0.1);
        assert_eq!(rect.max_y, 5.18);
    }

    #[test]
    fn angle_between_deg_cardinal_and_general_vectors() {
        assert_near(angle_between_deg((1.0, 0.0), (0.0, 1.0)), 90.0, 1e-12);
        assert_near(angle_between_deg((1.0, 0.0), (0.0, -1.0)), -90.0, 1e-12);

        // General asymmetric vectors: dot = -2, det = -23.
        let expected = (-23.0_f64).atan2(-2.0) * 180.0 / PI;
        assert_near(angle_between_deg((2.0, 3.0), (5.0, -4.0)), expected, 1e-12);
    }
}
