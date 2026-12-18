//! 2D schematic camera projection (world mm ↔ screen pixels) with focal-point zoom and fit-to-world.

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

/// 2D orthographic camera mapping schematic world coordinates (mm, Y-down) to canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// World X coordinate (mm) aligned with the canvas left edge (`local_x = 0`).
    pub pan_x: f64,
    /// World Y coordinate (mm) aligned with the canvas top edge (`local_y = 0`).
    pub pan_y: f64,
    /// Scale factor in pixels per millimeter.
    pub zoom: f64,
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
    pub fn visible_world_rect(self, viewport_w: f64, viewport_h: f64) -> WorldRect {
        let top_left = self.local_to_world(0.0, 0.0);
        let bottom_right = self.local_to_world(viewport_w.max(1.0), viewport_h.max(1.0));
        WorldRect::new(top_left.x, top_left.y, bottom_right.x, bottom_right.y)
    }

    /// Pans the camera by a canvas-local pixel delta `(delta_px_x, delta_px_y)`.
    ///
    /// Positive deltas move the world right/down under the viewport (natural drag/scroll pan).
    pub fn pan_by_pixels(&mut self, delta_px_x: f64, delta_px_y: f64) {
        self.pan_x -= delta_px_x / self.zoom;
        self.pan_y -= delta_px_y / self.zoom;
    }

    /// Multiplies zoom by `factor` while keeping the world point under `(anchor_px_x, anchor_px_y)`
    /// fixed on screen.
    pub fn zoom_at(&mut self, anchor_px_x: f64, anchor_px_y: f64, factor: f64) {
        let world_before = self.local_to_world(anchor_px_x, anchor_px_y);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM);
        self.pan_x = world_before.x - anchor_px_x / self.zoom;
        self.pan_y = world_before.y - anchor_px_y / self.zoom;
    }

    /// Frames `world_bounds` inside a viewport of `(viewport_w, viewport_h)` pixels with padding.
    pub fn fit_world(&mut self, world_bounds: WorldRect, viewport_w: f64, viewport_h: f64) {
        if viewport_w <= 1.0 || viewport_h <= 1.0 {
            return;
        }
        let padded = world_bounds.padded(14.0);
        let w = padded.width().max(20.0);
        let h = padded.height().max(20.0);

        let scale_x = (viewport_w * 0.90) / w;
        let scale_y = (viewport_h * 0.88) / h;
        self.zoom = scale_x
            .min(scale_y)
            .clamp(MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM);

        let center = padded.center();
        self.pan_x = center.x - (viewport_w * 0.5) / self.zoom;
        self.pan_y = center.y - (viewport_h * 0.5) / self.zoom;
    }

    /// Smoothly frames a specific target `rect` (e.g., Component, Unit, Pin, Block, or Net)
    /// inside a viewport of `(viewport_w, viewport_h)` pixels, capping zoom at
    /// [`MAX_FOCUS_ZOOM_PX_PER_MM`] so small targets stay legible with surrounding context.
    pub fn focus_rect(&mut self, rect: WorldRect, viewport_w: f64, viewport_h: f64) {
        if viewport_w <= 1.0 || viewport_h <= 1.0 {
            return;
        }
        let padded = rect.padded(10.0);
        let w = padded.width().max(18.0);
        let h = padded.height().max(18.0);

        let scale_x = (viewport_w * 0.65) / w;
        let scale_y = (viewport_h * 0.65) / h;
        self.zoom = scale_x
            .min(scale_y)
            .clamp(MIN_ZOOM_PX_PER_MM, MAX_FOCUS_ZOOM_PX_PER_MM);

        let center = padded.center();
        self.pan_x = center.x - (viewport_w * 0.5) / self.zoom;
        self.pan_y = center.y - (viewport_h * 0.5) / self.zoom;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn pan_by_pixels_and_zoom_at_update_coordinates_accurately() {
        let mut cam = Camera {
            pan_x: 10.0,
            pan_y: 20.0,
            zoom: 4.0,
        };
        cam.pan_by_pixels(20.0, 40.0);
        assert!(approx_eq(cam.pan_x, 5.0), "pan_x={}", cam.pan_x);
        assert!(approx_eq(cam.pan_y, 10.0), "pan_y={}", cam.pan_y);

        cam.zoom_at(100.0, 50.0, 2.0);
        assert!(approx_eq(cam.zoom, 8.0), "zoom={}", cam.zoom);
    }

    #[test]
    fn fit_world_and_focus_rect_guard_tiny_viewports_and_compute_exact_scales() {
        let wide = WorldRect::new(0.0, 0.0, 200.0, 20.0);
        let tall = WorldRect::new(0.0, 0.0, 20.0, 200.0);

        // Guard checks both viewport_w <= 1.0 and viewport_h <= 1.0 independently
        let initial = Camera {
            pan_x: 7.0,
            pan_y: 9.0,
            zoom: 5.0,
        };
        let mut cam = initial;
        cam.fit_world(wide, 1.0, 600.0);
        assert_eq!(cam, initial);
        cam.fit_world(wide, 800.0, 1.0);
        assert_eq!(cam, initial);
        cam.focus_rect(wide, 1.0, 600.0);
        assert_eq!(cam, initial);
        cam.focus_rect(wide, 800.0, 1.0);
        assert_eq!(cam, initial);

        // fit_world width-limited vs height-limited
        cam.fit_world(wide, 800.0, 600.0);
        assert!(
            approx_eq(cam.zoom, (800.0 * 0.90) / 228.0),
            "wide fit zoom={}",
            cam.zoom
        );
        cam.fit_world(tall, 800.0, 600.0);
        assert!(
            approx_eq(cam.zoom, (600.0 * 0.88) / 228.0),
            "tall fit zoom={}",
            cam.zoom
        );

        // focus_rect width-limited vs height-limited
        cam.focus_rect(wide, 800.0, 600.0);
        assert!(
            approx_eq(cam.zoom, (800.0 * 0.65) / 220.0),
            "wide focus zoom={}",
            cam.zoom
        );
        cam.focus_rect(tall, 800.0, 600.0);
        assert!(
            approx_eq(cam.zoom, (600.0 * 0.65) / 220.0),
            "tall focus zoom={}",
            cam.zoom
        );
    }
}
