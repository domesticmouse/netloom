//! Live scaled corner minimap sharing `Rc<SceneCache>` with the main canvas,
//! displaying Blocks, Units, routed Nets, synchronized Net illumination, and a
//! bidirectionally synchronized draggable viewport rectangle (ADR-0005).

use gpui_kit::{
    BorderStyle, Bounds, Corners, Edges, Hsla, PaintQuad, Pixels, Window, fill, hsla, point, px,
    rgb, size,
};
use netloom_core::model::PinState;

use crate::camera::{Camera, CameraError};
use crate::geometry::{WorldPoint, WorldRect};
use crate::scene::SceneCache;
use crate::selection::SelectionState;

/// Default width of the floating corner minimap in logical pixels.
pub const MINIMAP_WIDTH_PX: f32 = 240.0;
/// Default height of the floating corner minimap in logical pixels.
pub const MINIMAP_HEIGHT_PX: f32 = 158.0;
/// Inner padding inside the minimap frame in logical pixels.
const MINIMAP_PADDING_PX: f64 = 10.0;

/// Pure-Rust coordinate transform mapping schematic world space (mm) ↔ minimap local pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapTransform {
    /// Padded schematic world bounds shown inside the minimap.
    pub world_bounds: WorldRect,
    /// Minimap width in pixels.
    pub width_px: f64,
    /// Minimap height in pixels.
    pub height_px: f64,
    /// Uniform pixels-per-mm scale factor inside the minimap.
    pub scale: f64,
    /// Minimap-local X offset of `world_bounds.min_x`.
    pub offset_x: f64,
    /// Minimap-local Y offset of `world_bounds.min_y`.
    pub offset_y: f64,
}

impl MinimapTransform {
    /// Computes an aspect-preserving fit of `world_bounds` inside `(width_px, height_px)`.
    ///
    /// Returns `None` if `world_bounds` is invalid, dimensions are non-finite or `<= 0.0`,
    /// or the resulting scale/offsets are non-finite (or `scale <= 0.0`).
    pub fn try_new(world_bounds: WorldRect, width_px: f64, height_px: f64) -> Option<Self> {
        if !world_bounds.is_valid()
            || !width_px.is_finite()
            || !height_px.is_finite()
            || width_px <= 0.0
            || height_px <= 0.0
        {
            return None;
        }
        let padded = world_bounds.padded(8.0);
        if !padded.is_valid() {
            return None;
        }
        let world_w = padded.width().max(20.0);
        let world_h = padded.height().max(20.0);
        let avail_w = (width_px - 2.0 * MINIMAP_PADDING_PX).max(1.0);
        let avail_h = (height_px - 2.0 * MINIMAP_PADDING_PX).max(1.0);

        let scale = (avail_w / world_w).min(avail_h / world_h);
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let drawn_w = world_w * scale;
        let drawn_h = world_h * scale;

        let offset_x = (width_px - drawn_w) * 0.5;
        let offset_y = (height_px - drawn_h) * 0.5;
        if !offset_x.is_finite() || !offset_y.is_finite() {
            return None;
        }

        Some(Self {
            world_bounds: padded,
            width_px,
            height_px,
            scale,
            offset_x,
            offset_y,
        })
    }

    /// Projects a world-space point (mm) into minimap-local pixel coordinates `(mx, my)`.
    pub fn world_to_local(self, pt: WorldPoint) -> (f64, f64) {
        (
            self.offset_x + (pt.x - self.world_bounds.min_x) * self.scale,
            self.offset_y + (pt.y - self.world_bounds.min_y) * self.scale,
        )
    }

    /// Projects a minimap-local pixel coordinate `(mx, my)` into world space (mm).
    ///
    /// Returns `None` if `(mx, my)` or the projected coordinates are non-finite.
    pub fn local_to_world(self, mx: f64, my: f64) -> Option<WorldPoint> {
        if !mx.is_finite() || !my.is_finite() {
            return None;
        }
        let pt = WorldPoint::new(
            self.world_bounds.min_x + (mx - self.offset_x) / self.scale,
            self.world_bounds.min_y + (my - self.offset_y) / self.scale,
        );
        pt.is_finite().then_some(pt)
    }

    /// Projects the main canvas's visible camera viewport into a minimap-local rectangle
    /// `(x, y, width, height)` in pixels, returning `None` when the canvas viewport is invalid.
    pub fn viewport_rect_local(
        self,
        camera: Camera,
        canvas_width: f64,
        canvas_height: f64,
    ) -> Option<(f64, f64, f64, f64)> {
        let visible = camera
            .visible_world_rect(canvas_width, canvas_height)
            .ok()?;
        let (x0, y0) = self.world_to_local(WorldPoint::new(visible.min_x, visible.min_y));
        let (x1, y1) = self.world_to_local(WorldPoint::new(visible.max_x, visible.max_y));
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return None;
        }

        let rx0 = x0.clamp(1.0, (self.width_px - 2.0).max(1.0));
        let ry0 = y0.clamp(1.0, (self.height_px - 2.0).max(1.0));
        let rx1 = x1.clamp(1.0, (self.width_px - 1.0).max(1.0));
        let ry1 = y1.clamp(1.0, (self.height_px - 1.0).max(1.0));

        let w = (rx1 - rx0).max(8.0).min((self.width_px - rx0).max(1.0));
        let h = (ry1 - ry0).max(6.0).min((self.height_px - ry0).max(1.0));
        Some((rx0, ry0, w, h))
    }

    /// Centers `camera` so that the world point under minimap-local `(mx, my)` sits at the
    /// center of a main canvas of size `(canvas_width, canvas_height)`.
    pub fn center_camera_at(
        self,
        mx: f64,
        my: f64,
        camera: &mut Camera,
        canvas_width: f64,
        canvas_height: f64,
    ) -> Result<(), CameraError> {
        let target_world = self
            .local_to_world(mx, my)
            .ok_or(CameraError::NonFiniteInput("minimap_point"))?;
        camera.center_on(target_world, canvas_width, canvas_height)
    }
}

/// Immutable snapshot of camera, selection, and theme passed into the minimap `canvas` paint closure.
#[derive(Debug, Clone)]
pub struct MinimapPaintState {
    /// Active main-canvas camera transform.
    pub camera: Camera,
    /// Main canvas width in pixels.
    pub canvas_width: f64,
    /// Main canvas height in pixels.
    pub canvas_height: f64,
    /// Synchronized selection and Net-illumination state.
    pub selection: SelectionState,
    /// Whether the active UI theme is dark mode.
    pub dark_mode: bool,
}

#[derive(Clone, Copy)]
struct MinimapPalette {
    bg: Hsla,
    block_fill: Hsla,
    unit_fill: Hsla,
    unit_dim: Hsla,
    unit_selected: Hsla,
    unit_highlighted: Hsla,
    wire_normal: Hsla,
    wire_dim: Hsla,
    wire_illuminated: Hsla,
    pin_illuminated: Hsla,
    viewport_fill: Hsla,
    viewport_border: Hsla,
}

impl MinimapPalette {
    fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgb(0x000D_1017).into(),
                block_fill: hsla(217.0 / 360.0, 0.30, 0.22, 0.35),
                unit_fill: rgb(0x00D9_9B2E).into(),
                unit_dim: hsla(38.0 / 360.0, 0.35, 0.40, 0.24),
                unit_selected: rgb(0x0038_BDF8).into(),
                unit_highlighted: rgb(0x00FB_BF24).into(),
                wire_normal: hsla(142.0 / 360.0, 0.55, 0.50, 0.72),
                wire_dim: hsla(142.0 / 360.0, 0.30, 0.45, 0.16),
                wire_illuminated: rgb(0x0022_D3EE).into(),
                pin_illuminated: rgb(0x00FB_BF24).into(),
                viewport_fill: hsla(199.0 / 360.0, 0.89, 0.56, 0.14),
                viewport_border: rgb(0x0038_BDF8).into(),
            }
        } else {
            Self {
                bg: rgb(0x00F4_F2EC).into(),
                block_fill: hsla(215.0 / 360.0, 0.22, 0.84, 0.55),
                unit_fill: rgb(0x0084_0000).into(),
                unit_dim: hsla(0.0, 0.35, 0.35, 0.20),
                unit_selected: rgb(0x0002_84C7).into(),
                unit_highlighted: rgb(0x00D9_7706).into(),
                wire_normal: hsla(142.0 / 360.0, 0.65, 0.32, 0.72),
                wire_dim: hsla(142.0 / 360.0, 0.30, 0.35, 0.15),
                wire_illuminated: rgb(0x0002_84C7).into(),
                pin_illuminated: rgb(0x00D9_7706).into(),
                viewport_fill: hsla(201.0 / 360.0, 0.96, 0.40, 0.14),
                viewport_border: rgb(0x0002_84C7).into(),
            }
        }
    }
}

/// Paints the live scaled corner minimap directly from the shared `SceneCache`.
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
pub fn paint_minimap(
    bounds: Bounds<Pixels>,
    scene: &SceneCache,
    state: &MinimapPaintState,
    window: &mut Window,
) {
    let palette = MinimapPalette::for_mode(state.dark_mode);
    let w = f64::from(f32::from(bounds.size.width));
    let h = f64::from(f32::from(bounds.size.height));
    if w <= 2.0 || h <= 2.0 {
        return;
    }

    let Some(xform) = MinimapTransform::try_new(scene.world_bounds, w, h) else {
        return;
    };

    // 1. Background.
    window.paint_quad(fill(bounds, palette.bg));

    // 2. Block backdrop regions.
    let block_color = if state.selection.has_any_illumination() {
        hsla(
            palette.block_fill.h,
            palette.block_fill.s,
            palette.block_fill.l,
            palette.block_fill.a * 0.45,
        )
    } else {
        palette.block_fill
    };
    for block in &scene.blocks {
        let (x0, y0) =
            xform.world_to_local(WorldPoint::new(block.bounds.min_x, block.bounds.min_y));
        let (x1, y1) =
            xform.world_to_local(WorldPoint::new(block.bounds.max_x, block.bounds.max_y));
        window.paint_quad(fill(
            Bounds::new(
                point(
                    bounds.origin.x + px(as_f32(x0)),
                    bounds.origin.y + px(as_f32(y0)),
                ),
                size(
                    px(as_f32((x1 - x0).max(2.0))),
                    px(as_f32((y1 - y0).max(2.0))),
                ),
            ),
            block_color,
        ));
    }

    // 3. Routed Nets (unhighlighted pass first, illuminated Nets on top).
    for (net_name, routed) in &scene.routes.nets {
        if state.selection.is_net_illuminated(net_name) {
            continue;
        }
        let color = if state.selection.should_dim_net(net_name) {
            palette.wire_dim
        } else {
            palette.wire_normal
        };
        paint_minimap_wire_segments(bounds, xform, &routed.segments, 1.0, color, window);
    }

    // 4. Units.
    for unit in &scene.units {
        let (x0, y0) = xform.world_to_local(WorldPoint::new(unit.bounds.min_x, unit.bounds.min_y));
        let (x1, y1) = xform.world_to_local(WorldPoint::new(unit.bounds.max_x, unit.bounds.max_y));
        let color = if state.selection.is_unit_highlighted(&unit.unit_id) {
            palette.unit_highlighted
        } else if state.selection.is_unit_selected(&unit.unit_id) {
            palette.unit_selected
        } else if state.selection.should_dim_unit(unit) {
            palette.unit_dim
        } else {
            palette.unit_fill
        };
        window.paint_quad(fill(
            Bounds::new(
                point(
                    bounds.origin.x + px(as_f32(x0)),
                    bounds.origin.y + px(as_f32(y0)),
                ),
                size(
                    px(as_f32((x1 - x0).max(2.5))),
                    px(as_f32((y1 - y0).max(2.5))),
                ),
            ),
            color,
        ));
    }

    // 5. Illuminated Net segments & pin beacons on top so they pop clearly on the minimap.
    if state.selection.illuminated_net.is_some() || !state.selection.highlighted_nets.is_empty() {
        for (net_name, routed) in &scene.routes.nets {
            if !state.selection.is_net_illuminated(net_name) {
                continue;
            }
            paint_minimap_wire_segments(
                bounds,
                xform,
                &routed.segments,
                2.2,
                palette.wire_illuminated,
                window,
            );
        }

        // Also highlight every Pin attached to any illuminated Net (works for Power Rails too!).
        for unit in &scene.units {
            for pin in &unit.pins {
                if pin.hide {
                    continue;
                }
                if matches!(&pin.state, PinState::Connected { net } if state.selection.is_net_illuminated(net))
                {
                    let (px_x, px_y) = xform.world_to_local(pin.connection_point);
                    let r = 2.6_f32;
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(
                                bounds.origin.x + px(as_f32(px_x) - r),
                                bounds.origin.y + px(as_f32(px_y) - r),
                            ),
                            size(px(r * 2.0), px(r * 2.0)),
                        ),
                        corner_radii: Corners::all(px(r)),
                        background: palette.pin_illuminated.into(),
                        border_widths: Edges::default(),
                        border_color: Hsla::transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }
            }
        }
    }

    // 6. Draggable camera viewport rectangle.
    if let Some((vx, vy, vw, vh)) =
        xform.viewport_rect_local(state.camera, state.canvas_width, state.canvas_height)
    {
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(
                    bounds.origin.x + px(as_f32(vx)),
                    bounds.origin.y + px(as_f32(vy)),
                ),
                size(px(as_f32(vw)), px(as_f32(vh))),
            ),
            corner_radii: Corners::all(px(2.0)),
            background: palette.viewport_fill.into(),
            border_widths: Edges::all(px(1.5)),
            border_color: palette.viewport_border,
            border_style: BorderStyle::Solid,
        });
    }
}

fn paint_minimap_wire_segments(
    bounds: Bounds<Pixels>,
    xform: MinimapTransform,
    segments: &[crate::router::WireSegment],
    thickness_px: f64,
    color: Hsla,
    window: &mut Window,
) {
    let half = thickness_px * 0.5;
    for seg in segments {
        let (x0, y0) = xform.world_to_local(seg.start);
        let (x1, y1) = xform.world_to_local(seg.end);
        let min_x = x0.min(x1);
        let max_x = x0.max(x1);
        let min_y = y0.min(y1);
        let max_y = y0.max(y1);
        let rect = if (max_y - min_y) <= (max_x - min_x) {
            Bounds::new(
                point(
                    bounds.origin.x + px(as_f32(min_x)),
                    bounds.origin.y + px(as_f32(min_y - half)),
                ),
                size(
                    px(as_f32((max_x - min_x).max(1.0))),
                    px(as_f32(thickness_px)),
                ),
            )
        } else {
            Bounds::new(
                point(
                    bounds.origin.x + px(as_f32(min_x - half)),
                    bounds.origin.y + px(as_f32(min_y)),
                ),
                size(
                    px(as_f32(thickness_px)),
                    px(as_f32((max_y - min_y).max(1.0))),
                ),
            )
        };
        window.paint_quad(fill(rect, color));
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "grid/pixel coordinate values are bounded within target integer range"
)]
const fn as_f32(v: f64) -> f32 {
    v as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_rect_local_clamps_right_and_bottom_edges_exactly() {
        let bounds = WorldRect::new(0.0, 0.0, 100.0, 60.0);
        let xform = MinimapTransform::try_new(bounds, 240.0, 158.0).expect("valid minimap");

        // Camera panned completely past the right and bottom edges of the minimap:
        // rx0 clamps to width_px - 2.0, ry0 clamps to height_px - 2.0,
        // and w/h are capped by width_px - rx0 = 2.0 and height_px - ry0 = 2.0.
        let far_camera =
            Camera::try_new(500.0, 400.0, crate::camera::MIN_ZOOM_PX_PER_MM).expect("far camera");
        let (rx0, ry0, w, h) = xform
            .viewport_rect_local(far_camera, 100.0, 80.0)
            .expect("far viewport rect");
        assert!((rx0 - 238.0).abs() < 1e-6, "rx0={rx0}");
        assert!((ry0 - 156.0).abs() < 1e-6, "ry0={ry0}");
        assert!((w - 2.0).abs() < 1e-6, "w={w}");
        assert!((h - 2.0).abs() < 1e-6, "h={h}");

        // Camera starting inside the minimap and extending far past the right/bottom edges:
        // rx1 clamps to width_px - 1.0 and ry1 clamps to height_px - 1.0.
        let spanning_camera = Camera::try_new(10.0, 10.0, crate::camera::MIN_ZOOM_PX_PER_MM)
            .expect("spanning camera");
        let (sx0, sy0, sw, sh) = xform
            .viewport_rect_local(spanning_camera, 1000.0, 1000.0)
            .expect("spanning viewport rect");
        let expected_w = (240.0 - 1.0) - sx0;
        let expected_h = (158.0 - 1.0) - sy0;
        assert!(sx0 > 1.0 && sx0 < 200.0, "sx0={sx0}");
        assert!(sy0 > 1.0 && sy0 < 120.0, "sy0={sy0}");
        assert!(
            (sw - expected_w).abs() < 1e-6,
            "sw={sw}, expected={expected_w}"
        );
        assert!(
            (sh - expected_h).abs() < 1e-6,
            "sh={sh}, expected={expected_h}"
        );

        // Guard invalid try_new, local_to_world, viewport_rect_local, and center_camera_at inputs.
        assert!(
            MinimapTransform::try_new(WorldRect::new(0.0, f64::NAN, 10.0, 10.0), 240.0, 158.0)
                .is_none()
        );
        assert!(MinimapTransform::try_new(bounds, 0.0, 158.0).is_none());
        assert!(MinimapTransform::try_new(bounds, 240.0, f64::INFINITY).is_none());
        assert!(xform.local_to_world(f64::NAN, 10.0).is_none());
        assert!(
            xform
                .viewport_rect_local(spanning_camera, 1.0, 100.0)
                .is_none()
        );
        let mut cam = spanning_camera;
        assert_eq!(
            xform.center_camera_at(f64::NAN, 10.0, &mut cam, 800.0, 600.0),
            Err(CameraError::NonFiniteInput("minimap_point"))
        );
        assert_eq!(
            xform.center_camera_at(10.0, 10.0, &mut cam, 1.0, 600.0),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(cam, spanning_camera);
    }

    #[test]
    fn minimap_palette_hues_are_normalized_in_dark_and_light_modes() {
        let dark = MinimapPalette::for_mode(true);
        assert!((dark.block_fill.h - 217.0 / 360.0).abs() < 1e-5);
        assert!((dark.unit_dim.h - 38.0 / 360.0).abs() < 1e-5);
        assert!((dark.wire_normal.h - 142.0 / 360.0).abs() < 1e-5);
        assert!((dark.wire_dim.h - 142.0 / 360.0).abs() < 1e-5);
        assert!((dark.viewport_fill.h - 199.0 / 360.0).abs() < 1e-5);

        let light = MinimapPalette::for_mode(false);
        assert!((light.block_fill.h - 215.0 / 360.0).abs() < 1e-5);
        assert!((light.wire_normal.h - 142.0 / 360.0).abs() < 1e-5);
        assert!((light.wire_dim.h - 142.0 / 360.0).abs() < 1e-5);
        assert!((light.viewport_fill.h - 201.0 / 360.0).abs() < 1e-5);
    }

    #[test]
    fn as_f32_preserves_f64_values() {
        assert!((as_f32(2.5) - 2.5_f32).abs() < f32::EPSILON);
        assert!((as_f32(-3.25) - (-3.25_f32)).abs() < f32::EPSILON);
    }

    #[test]
    fn try_new_rejects_single_axis_offset_overflow() {
        // After padded(8.0), world_w = 21.0 and world_h = 20.0.
        // With f64::MAX dimensions, scale = f64::MAX / 21.0 rounds up so
        // drawn_w = 21.0 * scale overflows to +inf (offset_x = -inf) while
        // drawn_h = 20.0 * scale stays finite (offset_y is finite).
        let bounds = WorldRect::new(0.0, 0.0, 5.0, 4.0);
        assert!(MinimapTransform::try_new(bounds, f64::MAX, f64::MAX).is_none());
    }
}
