//! 2D schematic camera projection (world mm ↔ screen pixels) with focal-point zoom and fit-to-world.

use thiserror::Error;

use crate::geometry::{WorldPoint, WorldRect};

/// Minimum allowed zoom in pixels per millimeter.
pub const MIN_ZOOM_PX_PER_MM: f64 = 1.5;
/// Maximum allowed zoom in pixels per millimeter.
pub const MAX_ZOOM_PX_PER_MM: f64 = 64.0;
/// Maximum zoom used when auto-focusing a single target (Component, Unit, Pin, Net, or Block)
/// so small targets remain legible with surrounding context.
pub const MAX_FOCUS_ZOOM_PX_PER_MM: f64 = 16.0;
/// Default initial zoom in pixels per millimeter.
pub const DEFAULT_ZOOM_PX_PER_MM: f64 = 6.0;

/// Typed error returned by checked [`Camera`] constructors and mutators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CameraError {
    /// A numeric parameter was `NaN` or `±Inf`.
    #[error("camera parameter '{0}' must be finite")]
    NonFiniteInput(&'static str),
    /// Requested zoom fell outside `[MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM]`.
    #[error("camera zoom must be finite and within [{MIN_ZOOM_PX_PER_MM}, {MAX_ZOOM_PX_PER_MM}]")]
    InvalidZoom,
    /// Requested zoom multiplier was non-finite or `<= 0.0`.
    #[error("camera zoom factor must be finite and > 0.0")]
    InvalidZoomFactor,
    /// Viewport width or height was finite but `<= 1.0` px.
    #[error("camera viewport dimensions must both be > 1.0 px")]
    ViewportTooSmall,
    /// Target `WorldRect` had non-finite edges or inverted bounds (`min > max`).
    #[error("camera target world bounds must be finite with min <= max")]
    InvalidBounds,
    /// Candidate camera state overflowed to a non-finite coordinate or zoom.
    #[error("camera calculation produced non-finite output")]
    NonFiniteOutput,
}

/// 2D orthographic camera mapping schematic world coordinates (mm, Y-down) to canvas pixels.
///
/// Invariants enforced at construction and on every mutation:
/// - `pan_x` and `pan_y` are finite.
/// - `zoom` is finite and within `[MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// World X coordinate (mm) aligned with the canvas left edge (`local_x = 0`).
    pan_x: f64,
    /// World Y coordinate (mm) aligned with the canvas top edge (`local_y = 0`).
    pan_y: f64,
    /// Scale factor in pixels per millimeter.
    zoom: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            pan_x: -20.0,
            pan_y: -20.0,
            zoom: DEFAULT_ZOOM_PX_PER_MM,
        }
    }
}

impl Camera {
    /// Constructs a validated [`Camera`], enforcing finite `pan_x`/`pan_y` and `zoom` within
    /// `[MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM]`.
    pub fn try_new(pan_x: f64, pan_y: f64, zoom: f64) -> Result<Self, CameraError> {
        if !pan_x.is_finite() {
            return Err(CameraError::NonFiniteInput("pan_x"));
        }
        if !pan_y.is_finite() {
            return Err(CameraError::NonFiniteInput("pan_y"));
        }
        if !zoom.is_finite() || !(MIN_ZOOM_PX_PER_MM..=MAX_ZOOM_PX_PER_MM).contains(&zoom) {
            return Err(CameraError::InvalidZoom);
        }
        Ok(Self { pan_x, pan_y, zoom })
    }

    /// World X coordinate (mm) aligned with the canvas left edge (`local_x = 0`).
    pub const fn pan_x(self) -> f64 {
        self.pan_x
    }

    /// World Y coordinate (mm) aligned with the canvas top edge (`local_y = 0`).
    pub const fn pan_y(self) -> f64 {
        self.pan_y
    }

    /// Scale factor in pixels per millimeter.
    pub const fn zoom(self) -> f64 {
        self.zoom
    }

    fn validate_viewport(viewport_w: f64, viewport_h: f64) -> Result<(), CameraError> {
        if !viewport_w.is_finite() {
            return Err(CameraError::NonFiniteInput("viewport_w"));
        }
        if !viewport_h.is_finite() {
            return Err(CameraError::NonFiniteInput("viewport_h"));
        }
        if viewport_w <= 1.0 || viewport_h <= 1.0 {
            return Err(CameraError::ViewportTooSmall);
        }
        Ok(())
    }

    fn commit(
        &mut self,
        next_pan_x: f64,
        next_pan_y: f64,
        next_zoom: f64,
    ) -> Result<(), CameraError> {
        if !next_pan_x.is_finite()
            || !next_pan_y.is_finite()
            || !next_zoom.is_finite()
            || !(MIN_ZOOM_PX_PER_MM..=MAX_ZOOM_PX_PER_MM).contains(&next_zoom)
        {
            return Err(CameraError::NonFiniteOutput);
        }
        self.pan_x = next_pan_x;
        self.pan_y = next_pan_y;
        self.zoom = next_zoom;
        Ok(())
    }

    /// Projects a world-space point (mm) into canvas-local pixel coordinates `(x, y)`.
    pub fn world_to_local(self, world: WorldPoint) -> (f64, f64) {
        (
            (world.x - self.pan_x) * self.zoom,
            (world.y - self.pan_y) * self.zoom,
        )
    }

    /// Projects a canvas-local pixel coordinate `(local_x, local_y)` into world space (mm).
    pub fn local_to_world(self, local_x: f64, local_y: f64) -> WorldPoint {
        WorldPoint::new(
            self.pan_x + local_x / self.zoom,
            self.pan_y + local_y / self.zoom,
        )
    }

    /// Computes the visible world-space rectangle (mm) for a viewport of `(viewport_w, viewport_h)` pixels.
    pub fn visible_world_rect(
        self,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Result<WorldRect, CameraError> {
        Self::validate_viewport(viewport_w, viewport_h)?;
        let top_left = self.local_to_world(0.0, 0.0);
        let bottom_right = self.local_to_world(viewport_w, viewport_h);
        let rect = WorldRect::new(top_left.x, top_left.y, bottom_right.x, bottom_right.y);
        if !rect.is_valid() {
            return Err(CameraError::NonFiniteOutput);
        }
        Ok(rect)
    }

    /// Pans the camera by a canvas-local pixel delta `(delta_px_x, delta_px_y)`.
    ///
    /// Positive deltas move the world right/down under the viewport (natural drag/scroll pan).
    /// Leaves the camera unchanged on error.
    pub fn pan_by_pixels(&mut self, delta_px_x: f64, delta_px_y: f64) -> Result<(), CameraError> {
        if !delta_px_x.is_finite() {
            return Err(CameraError::NonFiniteInput("delta_px_x"));
        }
        if !delta_px_y.is_finite() {
            return Err(CameraError::NonFiniteInput("delta_px_y"));
        }
        let next_pan_x = self.pan_x - delta_px_x / self.zoom;
        let next_pan_y = self.pan_y - delta_px_y / self.zoom;
        self.commit(next_pan_x, next_pan_y, self.zoom)
    }

    /// Multiplies zoom by `factor` while keeping the world point under `(anchor_px_x, anchor_px_y)`
    /// fixed on screen. Leaves the camera unchanged on error.
    pub fn zoom_at(
        &mut self,
        anchor_px_x: f64,
        anchor_px_y: f64,
        factor: f64,
    ) -> Result<(), CameraError> {
        if !anchor_px_x.is_finite() {
            return Err(CameraError::NonFiniteInput("anchor_px_x"));
        }
        if !anchor_px_y.is_finite() {
            return Err(CameraError::NonFiniteInput("anchor_px_y"));
        }
        if !factor.is_finite() || factor <= 0.0 {
            return Err(CameraError::InvalidZoomFactor);
        }
        let world_before = self.local_to_world(anchor_px_x, anchor_px_y);
        let next_zoom = (self.zoom * factor).clamp(MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM);
        let next_pan_x = world_before.x - anchor_px_x / next_zoom;
        let next_pan_y = world_before.y - anchor_px_y / next_zoom;
        self.commit(next_pan_x, next_pan_y, next_zoom)
    }

    /// Centers the camera on `target_world` inside a viewport of `(viewport_w, viewport_h)` pixels.
    /// Leaves the camera unchanged on error.
    pub fn center_on(
        &mut self,
        target_world: WorldPoint,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Result<(), CameraError> {
        if !target_world.is_finite() {
            return Err(CameraError::NonFiniteInput("target_world"));
        }
        Self::validate_viewport(viewport_w, viewport_h)?;
        let next_pan_x = target_world.x - (viewport_w * 0.5) / self.zoom;
        let next_pan_y = target_world.y - (viewport_h * 0.5) / self.zoom;
        self.commit(next_pan_x, next_pan_y, self.zoom)
    }

    /// Frames `world_bounds` inside a viewport of `(viewport_w, viewport_h)` pixels with padding.
    /// Leaves the camera unchanged on error.
    pub fn fit_world(
        &mut self,
        world_bounds: WorldRect,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Result<(), CameraError> {
        Self::validate_viewport(viewport_w, viewport_h)?;
        if !world_bounds.is_valid() {
            return Err(CameraError::InvalidBounds);
        }
        let padded = world_bounds.padded(14.0);
        if !padded.is_valid() {
            return Err(CameraError::NonFiniteOutput);
        }
        let w = padded.width().max(20.0);
        let h = padded.height().max(20.0);
        if !w.is_finite() || !h.is_finite() {
            return Err(CameraError::NonFiniteOutput);
        }

        let scale_x = (viewport_w * 0.90) / w;
        let scale_y = (viewport_h * 0.88) / h;
        if !scale_x.is_finite() || !scale_y.is_finite() {
            return Err(CameraError::NonFiniteOutput);
        }
        let next_zoom = scale_x
            .min(scale_y)
            .clamp(MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM);

        let center = padded.center();
        let next_pan_x = center.x - (viewport_w * 0.5) / next_zoom;
        let next_pan_y = center.y - (viewport_h * 0.5) / next_zoom;
        self.commit(next_pan_x, next_pan_y, next_zoom)
    }

    /// Smoothly frames a specific target `rect` (e.g., Component, Unit, Pin, Block, or Net)
    /// inside a viewport of `(viewport_w, viewport_h)` pixels, capping zoom at
    /// [`MAX_FOCUS_ZOOM_PX_PER_MM`] so small targets stay legible with surrounding context.
    /// Leaves the camera unchanged on error.
    pub fn focus_rect(
        &mut self,
        rect: WorldRect,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Result<(), CameraError> {
        Self::validate_viewport(viewport_w, viewport_h)?;
        if !rect.is_valid() {
            return Err(CameraError::InvalidBounds);
        }
        let padded = rect.padded(10.0);
        if !padded.is_valid() {
            return Err(CameraError::NonFiniteOutput);
        }
        let w = padded.width().max(18.0);
        let h = padded.height().max(18.0);
        if !w.is_finite() || !h.is_finite() {
            return Err(CameraError::NonFiniteOutput);
        }

        let scale_x = (viewport_w * 0.65) / w;
        let scale_y = (viewport_h * 0.65) / h;
        if !scale_x.is_finite() || !scale_y.is_finite() {
            return Err(CameraError::NonFiniteOutput);
        }
        let next_zoom = scale_x
            .min(scale_y)
            .clamp(MIN_ZOOM_PX_PER_MM, MAX_FOCUS_ZOOM_PX_PER_MM);

        let center = padded.center();
        let next_pan_x = center.x - (viewport_w * 0.5) / next_zoom;
        let next_pan_y = center.y - (viewport_h * 0.5) / next_zoom;
        self.commit(next_pan_x, next_pan_y, next_zoom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn try_new_enforces_finite_pan_and_zoom_bounds() {
        assert!(Camera::try_new(0.0, 0.0, MIN_ZOOM_PX_PER_MM).is_ok());
        assert!(Camera::try_new(0.0, 0.0, MAX_ZOOM_PX_PER_MM).is_ok());
        assert_eq!(
            Camera::try_new(f64::NAN, 0.0, 4.0),
            Err(CameraError::NonFiniteInput("pan_x"))
        );
        assert_eq!(
            Camera::try_new(0.0, f64::INFINITY, 4.0),
            Err(CameraError::NonFiniteInput("pan_y"))
        );
        assert_eq!(
            Camera::try_new(0.0, 0.0, MIN_ZOOM_PX_PER_MM - 1e-6),
            Err(CameraError::InvalidZoom)
        );
        assert_eq!(
            Camera::try_new(0.0, 0.0, MAX_ZOOM_PX_PER_MM + 1e-6),
            Err(CameraError::InvalidZoom)
        );
        assert_eq!(
            Camera::try_new(0.0, 0.0, f64::NAN),
            Err(CameraError::InvalidZoom)
        );
    }

    #[test]
    fn pan_by_pixels_and_zoom_at_update_coordinates_accurately_and_guard_invalid_inputs() {
        let mut cam = Camera::try_new(10.0, 20.0, 4.0).expect("valid camera");
        cam.pan_by_pixels(20.0, 40.0).expect("pan");
        assert!(approx_eq(cam.pan_x(), 5.0), "pan_x={}", cam.pan_x());
        assert!(approx_eq(cam.pan_y(), 10.0), "pan_y={}", cam.pan_y());

        cam.zoom_at(100.0, 50.0, 2.0).expect("zoom");
        assert!(approx_eq(cam.zoom(), 8.0), "zoom={}", cam.zoom());

        let snapshot = cam;
        assert_eq!(
            cam.zoom_at(100.0, 50.0, f64::NAN),
            Err(CameraError::InvalidZoomFactor)
        );
        assert_eq!(
            cam.zoom_at(100.0, 50.0, 0.0),
            Err(CameraError::InvalidZoomFactor)
        );
        assert_eq!(
            cam.zoom_at(100.0, 50.0, -1.0),
            Err(CameraError::InvalidZoomFactor)
        );
        assert_eq!(
            cam.zoom_at(f64::NAN, 50.0, 2.0),
            Err(CameraError::NonFiniteInput("anchor_px_x"))
        );
        assert_eq!(
            cam.zoom_at(100.0, f64::INFINITY, 2.0),
            Err(CameraError::NonFiniteInput("anchor_px_y"))
        );
        assert_eq!(
            cam.pan_by_pixels(f64::NAN, 0.0),
            Err(CameraError::NonFiniteInput("delta_px_x"))
        );
        assert_eq!(
            cam.pan_by_pixels(0.0, f64::NEG_INFINITY),
            Err(CameraError::NonFiniteInput("delta_px_y"))
        );
        assert_eq!(cam, snapshot);

        // Output overflow preserves prior state atomically.
        let mut edge_cam = Camera::try_new(f64::MAX, 0.0, MIN_ZOOM_PX_PER_MM).expect("edge cam");
        let before = edge_cam;
        assert_eq!(
            edge_cam.pan_by_pixels(-f64::MAX, 0.0),
            Err(CameraError::NonFiniteOutput)
        );
        assert_eq!(edge_cam, before);
    }

    #[test]
    fn fit_world_focus_rect_center_on_and_visible_world_rect_guard_boundaries() {
        let wide = WorldRect::new(0.0, 0.0, 200.0, 20.0);
        let tall = WorldRect::new(0.0, 0.0, 20.0, 200.0);
        let point_rect = WorldRect::from_point(WorldPoint::new(10.0, 20.0));
        let inverted = WorldRect::new(10.0, 0.0, 5.0, 10.0);
        let nan_rect = WorldRect::new(0.0, f64::NAN, 10.0, 10.0);

        let initial = Camera::try_new(7.0, 9.0, 5.0).expect("initial camera");
        let mut cam = initial;

        assert_eq!(
            cam.fit_world(wide, 1.0, 600.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(
            cam.fit_world(wide, 800.0, 1.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(
            cam.fit_world(wide, f64::NAN, 600.0),
            Err(CameraError::NonFiniteInput("viewport_w"))
        );
        assert_eq!(
            cam.fit_world(wide, 800.0, f64::INFINITY),
            Err(CameraError::NonFiniteInput("viewport_h"))
        );
        assert_eq!(
            cam.fit_world(inverted, 800.0, 600.0),
            Err(CameraError::InvalidBounds)
        );
        assert_eq!(
            cam.fit_world(nan_rect, 800.0, 600.0),
            Err(CameraError::InvalidBounds)
        );
        assert_eq!(
            cam.focus_rect(wide, 1.0, 600.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(
            cam.focus_rect(wide, 800.0, 1.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(
            cam.center_on(WorldPoint::new(f64::NAN, 0.0), 800.0, 600.0),
            Err(CameraError::NonFiniteInput("target_world"))
        );
        assert_eq!(
            cam.center_on(WorldPoint::new(10.0, 20.0), 1.0, 600.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(
            cam.visible_world_rect(1.0, 600.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(
            cam.visible_world_rect(f64::INFINITY, 600.0),
            Err(CameraError::NonFiniteInput("viewport_w"))
        );
        assert_eq!(cam, initial);

        // Degenerate single-point rect is valid for focus_rect.
        cam.focus_rect(point_rect, 800.0, 600.0)
            .expect("single-point focus_rect");
        assert!(approx_eq(cam.zoom(), MAX_FOCUS_ZOOM_PX_PER_MM));

        // Exact scale computation on wide/tall rects.
        cam.fit_world(wide, 800.0, 600.0).expect("fit wide");
        assert!(
            approx_eq(cam.zoom(), (800.0 * 0.90) / 228.0),
            "fit_world wide zoom={}",
            cam.zoom()
        );
        cam.fit_world(tall, 800.0, 600.0).expect("fit tall");
        assert!(
            approx_eq(cam.zoom(), (600.0 * 0.88) / 228.0),
            "fit_world tall zoom={}",
            cam.zoom()
        );
        cam.focus_rect(wide, 800.0, 600.0).expect("focus wide");
        assert!(
            approx_eq(cam.zoom(), (800.0 * 0.65) / 220.0),
            "focus_rect wide zoom={}",
            cam.zoom()
        );
        cam.focus_rect(tall, 800.0, 600.0).expect("focus tall");
        assert!(
            approx_eq(cam.zoom(), (600.0 * 0.65) / 220.0),
            "focus_rect tall zoom={}",
            cam.zoom()
        );

        cam.center_on(WorldPoint::new(50.0, 40.0), 800.0, 600.0)
            .expect("center_on");
        let vis = cam
            .visible_world_rect(800.0, 600.0)
            .expect("visible_world_rect");
        assert!(approx_eq(vis.center().x, 50.0));
        assert!(approx_eq(vis.center().y, 40.0));
    }
}
