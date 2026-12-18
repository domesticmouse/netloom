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
    #[allow(clippy::cast_precision_loss)]
    let denom = steps as f64;
    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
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
    #[allow(clippy::cast_precision_loss)]
    let denom = steps as f64;
    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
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
    #[allow(clippy::cast_precision_loss)]
    let denom = steps as f64;

    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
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
            for pin in &sym_unit.pins {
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
