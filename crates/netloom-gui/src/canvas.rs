//! Full-bleed `gpui::canvas` vector renderer for KiCad 10 `.kicad_sym` symbols,
//! cached orthogonal A* wires (painted via `paint_quad`), Pin numbers/names,
//! Power Rail symbols, No-Connect `×` markers, Block regions, and Net illumination.

use gpui_kit::{
    App, BorderStyle, Bounds, Corners, Edges, FontWeight, Hsla, PaintQuad, PathBuilder, Pixels,
    Point, ShapedLine, TextAlign, TextRun, Window, fill, hsla, point, px, rgb, size,
};
use netloom_core::model::{AssemblyBucket, PinState};
use netloom_core::symbol::FillType;

use crate::camera::Camera;
use crate::geometry::{WorldPoint, WorldRect};
use crate::router::{RoutedNet, WireSegment};
use crate::scene::{PowerSymbolKind, RenderedGraphic, RenderedPin, SceneCache, UnitScene};
use crate::selection::SelectionState;

/// Dimming alpha multiplier applied to unrelated elements when a Net is illuminated.
const DIM_ALPHA_FACTOR: f32 = 0.24;

/// Immutable snapshot of selection, hover, and theme state passed into the `canvas` paint closure.
#[derive(Debug, Clone)]
pub struct CanvasPaintState {
    /// Active camera transform.
    pub camera: Camera,
    /// Synchronized selection and Net-illumination state.
    pub selection: SelectionState,
    /// Currently hovered `Unit::id`, if any.
    pub hovered_unit: Option<String>,
    /// Currently hovered `(unit_id, pin_number)`, if any.
    pub hovered_pin: Option<(String, String)>,
    /// Currently hovered routed Net name, if any.
    pub hovered_net: Option<String>,
    /// Active marquee selection box in world space, if dragging a box select.
    pub marquee_rect: Option<WorldRect>,
    /// Whether the active UI theme is dark mode.
    pub dark_mode: bool,
}

#[derive(Clone, Copy)]
struct SchematicPalette {
    bg: Hsla,
    grid_minor: Hsla,
    grid_major: Hsla,
    block_fill: Hsla,
    block_border: Hsla,
    block_label: Hsla,
    symbol_fill: Hsla,
    symbol_stroke: Hsla,
    symbol_missing: Hsla,
    pin_stroke: Hsla,
    pin_number: Hsla,
    pin_name: Hsla,
    refdes: Hsla,
    value: Hsla,
    net_label: Hsla,
    power_gnd: Hsla,
    power_pos: Hsla,
    power_neg: Hsla,
    no_connect: Hsla,
    selection_fill: Hsla,
    selection_stroke: Hsla,
    hover_stroke: Hsla,
    marquee_fill: Hsla,
    marquee_stroke: Hsla,
    dnp_tint: Hsla,
    wire_normal: Hsla,
    wire_hover: Hsla,
    wire_illuminated: Hsla,
    wire_illuminated_halo: Hsla,
    pin_selected: Hsla,
    pin_illuminated: Hsla,
    related_unit_stroke: Hsla,
    unit_highlighted_fill: Hsla,
    unit_highlighted_stroke: Hsla,
}

impl SchematicPalette {
    fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgb(0x0012_151C).into(),
                grid_minor: rgb(0x001C_222E).into(),
                grid_major: rgb(0x0027_3042).into(),
                block_fill: hsla(217.0 / 360.0, 0.32, 0.18, 0.32),
                block_border: rgb(0x0033_4155).into(),
                block_label: rgb(0x0094_A3B8).into(),
                symbol_fill: hsla(36.0 / 360.0, 0.32, 0.15, 0.88),
                symbol_stroke: rgb(0x00E5_A93C).into(),
                symbol_missing: rgb(0x00F4_3F5E).into(),
                pin_stroke: rgb(0x00D9_9B2E).into(),
                pin_number: rgb(0x0094_A3B8).into(),
                pin_name: rgb(0x005E_EAD4).into(),
                refdes: rgb(0x00F8_FAFC).into(),
                value: rgb(0x00CB_D5E1).into(),
                net_label: rgb(0x007D_D3FC).into(),
                power_gnd: rgb(0x004A_DE80).into(),
                power_pos: rgb(0x00F8_7171).into(),
                power_neg: rgb(0x0060_A5FA).into(),
                no_connect: rgb(0x00FB_923C).into(),
                selection_fill: hsla(199.0 / 360.0, 0.89, 0.56, 0.14),
                selection_stroke: rgb(0x0038_BDF8).into(),
                hover_stroke: hsla(199.0 / 360.0, 0.89, 0.65, 0.55),
                marquee_fill: hsla(199.0 / 360.0, 0.89, 0.56, 0.16),
                marquee_stroke: rgb(0x0038_BDF8).into(),
                dnp_tint: rgb(0x0094_A3B8).into(),
                wire_normal: rgb(0x004A_DE80).into(),
                wire_hover: rgb(0x007D_D3FC).into(),
                wire_illuminated: rgb(0x0022_D3EE).into(),
                wire_illuminated_halo: hsla(189.0 / 360.0, 0.94, 0.53, 0.28),
                pin_selected: rgb(0x0038_BDF8).into(),
                pin_illuminated: rgb(0x00FB_BF24).into(),
                related_unit_stroke: hsla(189.0 / 360.0, 0.90, 0.55, 0.45),
                unit_highlighted_fill: hsla(43.0 / 360.0, 0.96, 0.56, 0.18),
                unit_highlighted_stroke: rgb(0x00FB_BF24).into(),
            }
        } else {
            Self {
                bg: rgb(0x00FA_F9F5).into(),
                grid_minor: rgb(0x00EC_E8DF).into(),
                grid_major: rgb(0x00DD_D7C9).into(),
                block_fill: hsla(215.0 / 360.0, 0.24, 0.92, 0.55),
                block_border: rgb(0x00CB_D5E1).into(),
                block_label: rgb(0x0047_5569).into(),
                symbol_fill: rgb(0x00FF_F6D6).into(),
                symbol_stroke: rgb(0x0084_0000).into(),
                symbol_missing: rgb(0x00DC_2626).into(),
                pin_stroke: rgb(0x0084_0000).into(),
                pin_number: rgb(0x0052_525B).into(),
                pin_name: rgb(0x0000_6464).into(),
                refdes: rgb(0x0000_4080).into(),
                value: rgb(0x001E_293B).into(),
                net_label: rgb(0x0003_69A1).into(),
                power_gnd: rgb(0x0015_803D).into(),
                power_pos: rgb(0x00B9_1C1C).into(),
                power_neg: rgb(0x001D_4ED8).into(),
                no_connect: rgb(0x00C2_410C).into(),
                selection_fill: hsla(201.0 / 360.0, 0.96, 0.40, 0.12),
                selection_stroke: rgb(0x0002_84C7).into(),
                hover_stroke: hsla(201.0 / 360.0, 0.96, 0.40, 0.50),
                marquee_fill: hsla(201.0 / 360.0, 0.96, 0.40, 0.14),
                marquee_stroke: rgb(0x0002_84C7).into(),
                dnp_tint: rgb(0x0064_748B).into(),
                wire_normal: rgb(0x0015_803D).into(),
                wire_hover: rgb(0x0003_69A1).into(),
                wire_illuminated: rgb(0x0002_84C7).into(),
                wire_illuminated_halo: hsla(201.0 / 360.0, 0.96, 0.40, 0.22),
                pin_selected: rgb(0x0002_84C7).into(),
                pin_illuminated: rgb(0x00D9_7706).into(),
                related_unit_stroke: hsla(201.0 / 360.0, 0.90, 0.40, 0.45),
                unit_highlighted_fill: hsla(38.0 / 360.0, 0.92, 0.50, 0.16),
                unit_highlighted_stroke: rgb(0x00D9_7706).into(),
            }
        }
    }
}

fn dim_color(color: Hsla, dim: bool) -> Hsla {
    if dim {
        hsla(color.h, color.s * 0.55, color.l, color.a * DIM_ALPHA_FACTOR)
    } else {
        color
    }
}

/// Paints the entire schematic scene into `bounds` using GPUI primitives.
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
pub fn paint_schematic_canvas(
    bounds: Bounds<Pixels>,
    scene: &SceneCache,
    state: &CanvasPaintState,
    window: &mut Window,
    cx: &mut App,
) {
    let palette = SchematicPalette::for_mode(state.dark_mode);
    let camera = state.camera;

    // 1. Full-bleed background quad.
    window.paint_quad(fill(bounds, palette.bg));

    let view_w = f64::from(f32::from(bounds.size.width));
    let view_h = f64::from(f32::from(bounds.size.height));
    if !view_w.is_finite() || !view_h.is_finite() || view_w <= 0.0 || view_h <= 0.0 {
        return;
    }

    let visible_world = WorldRect::new(
        camera.pan_x() - 20.0,
        camera.pan_y() - 20.0,
        camera.pan_x() + view_w / camera.zoom() + 20.0,
        camera.pan_y() + view_h / camera.zoom() + 20.0,
    );

    // 2. Fast quad-based schematic grid.
    paint_grid(bounds, camera, visible_world, &palette, window);

    // 3. Block backdrop regions (dimmed while any Net or viewport highlight is active).
    let dim_blocks = state.selection.has_any_illumination();
    for block in &scene.blocks {
        if !block.bounds.intersects(visible_world) {
            continue;
        }
        let rect = world_rect_to_screen(bounds, camera, block.bounds);
        window.paint_quad(PaintQuad {
            bounds: rect,
            corner_radii: Corners::all(px(6.0)),
            background: dim_color(palette.block_fill, dim_blocks).into(),
            border_widths: Edges::all(px(1.0)),
            border_color: dim_color(palette.block_border, dim_blocks),
            border_style: BorderStyle::Solid,
        });

        let font_size = (camera.zoom() * 1.9).clamp(10.0, 16.0);
        let label = format!("{} ({})", block.name, block.unit_count);
        let origin = point(rect.origin.x + px(8.0), rect.origin.y + px(5.0));
        paint_text(
            &label,
            origin,
            font_size,
            dim_color(palette.block_label, dim_blocks),
            FontWeight::SEMIBOLD,
            window,
            cx,
        );
    }

    // 4. Routed orthogonal Net wires (non-illuminated pass via fast `paint_quad`).
    let base_wire_px = (0.24 * camera.zoom()).clamp(1.3, 3.2);
    for (net_name, routed) in &scene.routes.nets {
        if state.selection.is_net_illuminated(net_name) {
            continue;
        }
        if !routed.bounds.padded(4.0).intersects(visible_world) {
            continue;
        }
        let is_hovered = state.hovered_net.as_deref() == Some(net_name.as_str());
        let is_dimmed = state.selection.should_dim_net(net_name);
        let color = if is_hovered {
            palette.wire_hover
        } else {
            dim_color(palette.wire_normal, is_dimmed)
        };
        let thickness = if is_hovered {
            base_wire_px + 0.9
        } else {
            base_wire_px
        };
        paint_routed_net(
            bounds,
            camera,
            routed,
            visible_world,
            thickness,
            color,
            None,
            window,
        );
    }

    // 5. Units (symbol bodies, pins, pin names/numbers, power rails, no-connects, labels).
    for unit in &scene.units {
        if !unit.bounds.padded(10.0).intersects(visible_world) {
            continue;
        }
        let flags = UnitPaintFlags {
            is_selected: state.selection.is_unit_selected(&unit.unit_id),
            is_highlighted: state.selection.is_unit_highlighted(&unit.unit_id),
            is_hovered: state.hovered_unit.as_deref() == Some(unit.unit_id.as_str()),
            is_dimmed: state.selection.should_dim_unit(unit),
            touches_illuminated: state.selection.unit_touches_illuminated_net(unit),
        };
        paint_unit(
            bounds, camera, unit, flags, state, scene, &palette, window, cx,
        );
    }

    // 6. Illuminated Nets painted on top with glow halo + floating net badge.
    for (net_name, routed) in &scene.routes.nets {
        if !state.selection.is_net_illuminated(net_name)
            || !routed.bounds.padded(8.0).intersects(visible_world)
        {
            continue;
        }
        let hi_thickness = (base_wire_px + 1.5).clamp(2.8, 5.0);
        paint_routed_net(
            bounds,
            camera,
            routed,
            visible_world,
            hi_thickness,
            palette.wire_illuminated,
            Some(palette.wire_illuminated_halo),
            window,
        );
        paint_illuminated_net_badge(bounds, camera, routed, visible_world, &palette, window, cx);
    }

    // 7. Active marquee selection box.
    if let Some(marquee) = state.marquee_rect {
        let rect = world_rect_to_screen(bounds, camera, marquee);
        window.paint_quad(PaintQuad {
            bounds: rect,
            corner_radii: Corners::all(px(2.0)),
            background: palette.marquee_fill.into(),
            border_widths: Edges::all(px(1.5)),
            border_color: palette.marquee_stroke,
            border_style: BorderStyle::Solid,
        });
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit rendering/mutation parameters kept flat without wrapper struct"
)]
fn paint_routed_net(
    bounds: Bounds<Pixels>,
    camera: Camera,
    routed: &RoutedNet,
    visible_world: WorldRect,
    thickness_px: f64,
    color: Hsla,
    halo_color: Option<Hsla>,
    window: &mut Window,
) {
    if let Some(halo) = halo_color {
        let halo_px = thickness_px + 5.0;
        for seg in &routed.segments {
            if !seg.bounds().padded(2.0).intersects(visible_world) {
                continue;
            }
            paint_orthogonal_wire_quad(bounds, camera, *seg, halo_px, halo, window);
        }
    }

    for seg in &routed.segments {
        if !seg.bounds().padded(2.0).intersects(visible_world) {
            continue;
        }
        paint_orthogonal_wire_quad(bounds, camera, *seg, thickness_px, color, window);
    }

    let junc_r = (thickness_px * 1.45).clamp(2.4, 5.5);
    for &junc in &routed.junctions {
        if !visible_world.contains(junc) {
            continue;
        }
        let s = world_to_screen(bounds, camera, junc);
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(s.x - px(as_f32(junc_r)), s.y - px(as_f32(junc_r))),
                size(px(as_f32(junc_r * 2.0)), px(as_f32(junc_r * 2.0))),
            ),
            corner_radii: Corners::all(px(as_f32(junc_r))),
            background: color.into(),
            border_widths: Edges::default(),
            border_color: Hsla::transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }
}

/// Paints a strictly horizontal or vertical wire segment using a single GPU `paint_quad`.
fn paint_orthogonal_wire_quad(
    bounds: Bounds<Pixels>,
    camera: Camera,
    seg: WireSegment,
    thickness_px: f64,
    color: Hsla,
    window: &mut Window,
) {
    let a = world_to_screen(bounds, camera, seg.start);
    let b = world_to_screen(bounds, camera, seg.end);
    let half = px(as_f32(thickness_px * 0.5));
    let thick = px(as_f32(thickness_px));

    let min_x = a.x.min(b.x);
    let max_x = a.x.max(b.x);
    let min_y = a.y.min(b.y);
    let max_y = a.y.max(b.y);

    let quad_bounds = if seg.is_horizontal() {
        Bounds::new(
            point(min_x - half, min_y - half),
            size((max_x - min_x) + thick, thick),
        )
    } else {
        Bounds::new(
            point(min_x - half, min_y - half),
            size(thick, (max_y - min_y) + thick),
        )
    };
    window.paint_quad(fill(quad_bounds, color));
}

fn paint_illuminated_net_badge(
    bounds: Bounds<Pixels>,
    camera: Camera,
    routed: &RoutedNet,
    visible_world: WorldRect,
    palette: &SchematicPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let longest = routed
        .segments
        .iter()
        .filter(|s| s.bounds().intersects(visible_world))
        .max_by(|a, b| {
            let la = a.start.distance_to(a.end);
            let lb = b.start.distance_to(b.end);
            la.total_cmp(&lb)
        });
    let Some(seg) = longest else {
        return;
    };
    let mid_w = WorldPoint::new(
        f64::midpoint(seg.start.x, seg.end.x),
        f64::midpoint(seg.start.y, seg.end.y),
    );
    let mid_s = world_to_screen(bounds, camera, mid_w);
    let font_size = (camera.zoom() * 1.35).clamp(10.0, 14.0);
    let line = shape_canvas_text(
        &routed.net_name,
        font_size,
        palette.bg,
        FontWeight::SEMIBOLD,
        window,
    );
    let pad_x = px(6.0);
    let pad_y = px(2.0);
    let badge_w = line.width + pad_x * 2.0;
    let badge_h = px(as_f32(font_size * 1.25)) + pad_y * 2.0;
    let badge_origin = point(mid_s.x - badge_w * 0.5, mid_s.y - badge_h - px(4.0));

    window.paint_quad(PaintQuad {
        bounds: Bounds::new(badge_origin, size(badge_w, badge_h)),
        corner_radii: Corners::all(px(4.0)),
        background: palette.wire_illuminated.into(),
        border_widths: Edges::default(),
        border_color: Hsla::transparent_black(),
        border_style: BorderStyle::Solid,
    });
    let _ = line.paint(
        point(badge_origin.x + pad_x, badge_origin.y + pad_y),
        px(as_f32(font_size * 1.25)),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

fn paint_grid(
    bounds: Bounds<Pixels>,
    camera: Camera,
    visible_world: WorldRect,
    palette: &SchematicPalette,
    window: &mut Window,
) {
    // Adaptive grid pitch so lines stay clean and never saturate at low zoom.
    let minor_mm = if camera.zoom() >= 10.0 {
        2.54
    } else if camera.zoom() >= 4.0 {
        5.08
    } else {
        12.7
    };
    let major_mm = minor_mm * 5.0;

    let start_x = (visible_world.min_x / minor_mm).floor() * minor_mm;
    let end_x = (visible_world.max_x / minor_mm).ceil() * minor_mm;
    let start_y = (visible_world.min_y / minor_mm).floor() * minor_mm;
    let end_y = (visible_world.max_y / minor_mm).ceil() * minor_mm;

    let mut x = start_x;
    let mut guard = 0_usize;
    while x <= end_x && guard < 400 {
        let sx = world_x_to_screen(bounds, camera, x);
        let is_major = (x / major_mm - (x / major_mm).round()).abs() < 1e-3;
        let color = if is_major {
            palette.grid_major
        } else {
            palette.grid_minor
        };
        window.paint_quad(fill(
            Bounds::new(
                point(sx, bounds.origin.y),
                size(px(1.0), bounds.size.height),
            ),
            color,
        ));
        x += minor_mm;
        guard += 1;
    }

    let mut y = start_y;
    guard = 0;
    while y <= end_y && guard < 400 {
        let sy = world_y_to_screen(bounds, camera, y);
        let is_major = (y / major_mm - (y / major_mm).round()).abs() < 1e-3;
        let color = if is_major {
            palette.grid_major
        } else {
            palette.grid_minor
        };
        window.paint_quad(fill(
            Bounds::new(point(bounds.origin.x, sy), size(bounds.size.width, px(1.0))),
            color,
        ));
        y += minor_mm;
        guard += 1;
    }
}

#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI/domain state flags modeled directly as booleans"
)]
struct UnitPaintFlags {
    is_selected: bool,
    is_highlighted: bool,
    is_hovered: bool,
    is_dimmed: bool,
    touches_illuminated: bool,
}

#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI/domain state flags modeled directly as booleans"
)]
struct PinPaintFlags {
    is_selected: bool,
    is_hovered: bool,
    is_illuminated: bool,
    is_dimmed: bool,
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "canvas paint helper keeps all layout parameters and drawing steps together"
)]
fn paint_unit(
    bounds: Bounds<Pixels>,
    camera: Camera,
    unit: &UnitScene,
    flags: UnitPaintFlags,
    state: &CanvasPaintState,
    scene: &SceneCache,
    palette: &SchematicPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let UnitPaintFlags {
        is_selected,
        is_highlighted,
        is_hovered,
        is_dimmed,
        touches_illuminated,
    } = flags;
    // Selection, viewport_highlight, illuminated-net relation, or hover highlight behind the symbol.
    if is_selected || is_highlighted || is_hovered || touches_illuminated {
        let highlight_rect = world_rect_to_screen(bounds, camera, unit.bounds.padded(1.6));
        let (bg, border, border_w) = if is_highlighted {
            (
                palette.unit_highlighted_fill,
                palette.unit_highlighted_stroke,
                px(2.0),
            )
        } else if is_selected {
            (palette.selection_fill, palette.selection_stroke, px(1.5))
        } else if touches_illuminated {
            (
                Hsla::transparent_black(),
                palette.related_unit_stroke,
                px(1.25),
            )
        } else {
            (Hsla::transparent_black(), palette.hover_stroke, px(1.0))
        };
        window.paint_quad(PaintQuad {
            bounds: highlight_rect,
            corner_radii: Corners::all(px(4.0)),
            background: bg.into(),
            border_widths: Edges::all(border_w),
            border_color: border,
            border_style: BorderStyle::Solid,
        });
    }

    let base_stroke = if unit.missing_symbol {
        palette.symbol_missing
    } else if unit.assembly_bucket == AssemblyBucket::Dnp {
        palette.dnp_tint
    } else {
        palette.symbol_stroke
    };
    let stroke_color = dim_color(base_stroke, is_dimmed);
    let body_fill_color = dim_color(palette.symbol_fill, is_dimmed);

    // Paint symbol body graphics (fills first, then crisp strokes).
    for graphic in &unit.graphics {
        match graphic {
            RenderedGraphic::Polyline {
                points,
                closed,
                stroke_width_mm,
                fill: fill_type,
            } => {
                if points.len() < 2 {
                    continue;
                }
                if *closed && *fill_type != FillType::None {
                    let fill_color = match fill_type {
                        FillType::Background => body_fill_color,
                        FillType::Outline => stroke_color,
                        FillType::None => Hsla::transparent_black(),
                    };
                    let mut builder = PathBuilder::fill();
                    builder.move_to(world_to_screen(bounds, camera, points[0]));
                    for &pt in &points[1..] {
                        builder.line_to(world_to_screen(bounds, camera, pt));
                    }
                    builder.close();
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, fill_color);
                    }
                }

                let stroke_px = (stroke_width_mm * camera.zoom()).clamp(1.2, 4.5);
                paint_polyline_stroke(bounds, camera, points, stroke_px, stroke_color, window);
            }
            RenderedGraphic::Text {
                text,
                at,
                font_height_mm,
            } => {
                let font_size = (font_height_mm * camera.zoom()).clamp(8.0, 22.0);
                let pt = world_to_screen(bounds, camera, *at);
                paint_text(
                    text,
                    point(pt.x, pt.y - px(as_f32(font_size * 0.5))),
                    font_size,
                    stroke_color,
                    FontWeight::NORMAL,
                    window,
                    cx,
                );
            }
        }
    }

    // Paint Pins (stems, bubbles/clocks, numbers, names, power rails, no-connect markers).
    for pin in &unit.pins {
        if pin.hide {
            continue;
        }
        let pin_is_selected = state
            .selection
            .selected_pin
            .as_ref()
            .is_some_and(|sp| sp.unit_id == unit.unit_id && sp.pin_number == pin.number);
        let pin_is_hovered = state
            .hovered_pin
            .as_ref()
            .is_some_and(|(uid, pnum)| uid == &unit.unit_id && pnum == &pin.number);
        let pin_on_illuminated_net = matches!(
            &pin.state,
            PinState::Connected { net } if state.selection.is_net_illuminated(net)
        );
        let pin_dimmed = is_dimmed
            || (state.selection.has_any_illumination()
                && !pin_on_illuminated_net
                && !pin_is_selected
                && !is_highlighted);
        paint_pin(
            bounds,
            camera,
            pin,
            PinPaintFlags {
                is_selected: pin_is_selected,
                is_hovered: pin_is_hovered,
                is_illuminated: pin_on_illuminated_net,
                is_dimmed: pin_dimmed,
            },
            scene,
            palette,
            window,
            cx,
        );
    }

    // Paint Refdes and Value labels when readable.
    if camera.zoom() >= 2.2 {
        let label_font = (camera.zoom() * 1.45).clamp(9.0, 15.0);
        let value_font = (camera.zoom() * 1.25).clamp(8.0, 13.0);
        let center_x = unit.bounds.center().x;

        let ref_text = if unit.assembly_bucket == AssemblyBucket::Dnp {
            format!("{} (DNP)", unit.display_refdes)
        } else {
            unit.display_refdes.clone()
        };

        let top_anchor =
            world_to_screen(bounds, camera, WorldPoint::new(center_x, unit.bounds.min_y));
        paint_text_centered(
            &ref_text,
            point(top_anchor.x, top_anchor.y - px(as_f32(label_font + 3.0))),
            label_font,
            dim_color(palette.refdes, is_dimmed),
            FontWeight::SEMIBOLD,
            window,
            cx,
        );

        if !unit.value.is_empty() && camera.zoom() >= 3.0 {
            let bot_anchor =
                world_to_screen(bounds, camera, WorldPoint::new(center_x, unit.bounds.max_y));
            paint_text_centered(
                &unit.value,
                point(bot_anchor.x, bot_anchor.y + px(2.0)),
                value_font,
                dim_color(palette.value, is_dimmed),
                FontWeight::NORMAL,
                window,
                cx,
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "canvas paint helper keeps all layout parameters and drawing steps together"
)]
fn paint_pin(
    bounds: Bounds<Pixels>,
    camera: Camera,
    pin: &RenderedPin,
    flags: PinPaintFlags,
    scene: &SceneCache,
    palette: &SchematicPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let PinPaintFlags {
        is_selected,
        is_hovered,
        is_illuminated,
        is_dimmed,
    } = flags;
    let tip = world_to_screen(bounds, camera, pin.connection_point);
    let body = world_to_screen(bounds, camera, pin.body_point);
    let stem_px = (0.18 * camera.zoom()).clamp(1.1, 3.0);
    let stem_color = if is_illuminated {
        palette.wire_illuminated
    } else if is_selected {
        palette.pin_selected
    } else {
        dim_color(palette.pin_stroke, is_dimmed)
    };

    // 1. Pin stem line.
    paint_segment(
        tip,
        body,
        if is_illuminated || is_selected {
            stem_px + 0.8
        } else {
            stem_px
        },
        stem_color,
        window,
    );

    // 2. Outer pin tip connection dot (+ luminous ring if selected, hovered, or on illuminated Net).
    let dot_r = (0.28 * camera.zoom()).clamp(1.5, 3.5);
    let dot_color = if is_illuminated {
        palette.pin_illuminated
    } else if is_selected {
        palette.pin_selected
    } else {
        dim_color(palette.pin_stroke, is_dimmed)
    };
    if is_selected || is_illuminated || is_hovered {
        let ring_r = (dot_r + 3.2).clamp(4.5, 8.5);
        let ring_color = if is_selected {
            palette.pin_selected
        } else if is_illuminated {
            palette.pin_illuminated
        } else {
            palette.hover_stroke
        };
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(tip.x - px(as_f32(ring_r)), tip.y - px(as_f32(ring_r))),
                size(px(as_f32(ring_r * 2.0)), px(as_f32(ring_r * 2.0))),
            ),
            corner_radii: Corners::all(px(as_f32(ring_r))),
            background: hsla(ring_color.h, ring_color.s, ring_color.l, 0.22).into(),
            border_widths: Edges::all(px(1.5)),
            border_color: ring_color,
            border_style: BorderStyle::Solid,
        });
    }

    window.paint_quad(PaintQuad {
        bounds: Bounds::new(
            point(tip.x - px(as_f32(dot_r)), tip.y - px(as_f32(dot_r))),
            size(px(as_f32(dot_r * 2.0)), px(as_f32(dot_r * 2.0))),
        ),
        corner_radii: Corners::all(px(as_f32(dot_r))),
        background: dot_color.into(),
        border_widths: Edges::default(),
        border_color: Hsla::transparent_black(),
        border_style: BorderStyle::Solid,
    });

    // 3. Inverted bubble (if graphic_style contains "inverted").
    if pin.graphic_style.contains("inverted") {
        let bubble_r = 0.65;
        let center_w = WorldPoint::new(
            pin.body_point.x + pin.outward_dir.0 * bubble_r,
            pin.body_point.y + pin.outward_dir.1 * bubble_r,
        );
        let center_s = world_to_screen(bounds, camera, center_w);
        let r_px = (bubble_r * camera.zoom()).clamp(2.5, 8.0);
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(center_s.x - px(as_f32(r_px)), center_s.y - px(as_f32(r_px))),
                size(px(as_f32(r_px * 2.0)), px(as_f32(r_px * 2.0))),
            ),
            corner_radii: Corners::all(px(as_f32(r_px))),
            background: palette.bg.into(),
            border_widths: Edges::all(px(as_f32(stem_px))),
            border_color: stem_color,
            border_style: BorderStyle::Solid,
        });
    }

    // 4. Pin number (outside along stem) & Pin name (inside body, e.g., TL074 "+" / "-" / "V+").
    if camera.zoom() >= 3.2 {
        let pin_font = (camera.zoom() * 1.15).clamp(8.0, 14.0);
        let num_color = dim_color(palette.pin_number, is_dimmed);
        let name_color = dim_color(palette.pin_name, is_dimmed);

        if !pin.hide_number && !pin.number.is_empty() {
            let mid = WorldPoint::new(
                f64::midpoint(pin.connection_point.x, pin.body_point.x),
                f64::midpoint(pin.connection_point.y, pin.body_point.y),
            );
            let mid_s = world_to_screen(bounds, camera, mid);
            let horizontal_stem = pin.inward_dir.0.abs() >= pin.inward_dir.1.abs();
            let num_pos = if horizontal_stem {
                point(mid_s.x, mid_s.y - px(as_f32(pin_font + 1.5)))
            } else {
                point(
                    mid_s.x - px(as_f32(pin_font * 0.85)),
                    mid_s.y - px(as_f32(pin_font * 0.5)),
                )
            };
            paint_text_centered(
                &pin.number,
                num_pos,
                pin_font,
                num_color,
                FontWeight::NORMAL,
                window,
                cx,
            );
        }

        if !pin.hide_name && !pin.name.is_empty() {
            let inward_mm = pin.name_offset_mm + 0.9;
            let anchor_w = WorldPoint::new(
                pin.body_point.x + pin.inward_dir.0 * inward_mm,
                pin.body_point.y + pin.inward_dir.1 * inward_mm,
            );
            let anchor_s = world_to_screen(bounds, camera, anchor_w);
            let name_font = (camera.zoom() * 1.25).clamp(8.5, 15.0);

            if pin.inward_dir.0 > 0.5 {
                // Left-side pin: name sits to the right of body_point (inside symbol).
                paint_text(
                    &pin.name,
                    point(anchor_s.x, anchor_s.y - px(as_f32(name_font * 0.55))),
                    name_font,
                    name_color,
                    FontWeight::SEMIBOLD,
                    window,
                    cx,
                );
            } else if pin.inward_dir.0 < -0.5 {
                // Right-side pin: right-align name to the left of body_point.
                paint_text_right_aligned(
                    &pin.name,
                    point(anchor_s.x, anchor_s.y - px(as_f32(name_font * 0.55))),
                    name_font,
                    name_color,
                    FontWeight::SEMIBOLD,
                    window,
                    cx,
                );
            } else {
                // Top/bottom pin (e.g. TL074 V+ / V-): center horizontally.
                paint_text_centered(
                    &pin.name,
                    point(anchor_s.x, anchor_s.y - px(as_f32(name_font * 0.55))),
                    name_font,
                    name_color,
                    FontWeight::SEMIBOLD,
                    window,
                    cx,
                );
            }
        }
    }

    // 5. Power Rail symbol (+12V, -12V, GND, etc.) OR No-Connect (×) OR unrouted signal net stub.
    if let Some((ref net_name, rail_kind)) = pin.power_rail {
        paint_power_rail_symbol(
            bounds,
            camera,
            pin,
            net_name,
            rail_kind,
            is_illuminated,
            is_dimmed,
            palette,
            window,
            cx,
        );
    } else if matches!(pin.state, PinState::NoConnect) {
        paint_no_connect_marker(
            bounds,
            camera,
            pin.connection_point,
            is_dimmed,
            palette,
            window,
        );
    } else if let PinState::Connected { ref net } = pin.state
        && (!scene.routes.nets.contains_key(net) && camera.zoom() >= 4.2 || is_illuminated)
    {
        paint_signal_net_stub(bounds, camera, pin, net, is_dimmed, palette, window, cx);
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "canvas paint helper keeps all layout parameters and drawing steps together"
)]
fn paint_power_rail_symbol(
    bounds: Bounds<Pixels>,
    camera: Camera,
    pin: &RenderedPin,
    net_name: &str,
    kind: PowerSymbolKind,
    is_illuminated: bool,
    is_dimmed: bool,
    palette: &SchematicPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let base_color = if is_illuminated {
        palette.wire_illuminated
    } else {
        match kind {
            PowerSymbolKind::Ground => palette.power_gnd,
            PowerSymbolKind::PositiveSupply => palette.power_pos,
            PowerSymbolKind::NegativeSupply => palette.power_neg,
        }
    };
    let color = dim_color(base_color, is_dimmed && !is_illuminated);

    let stroke_px = (0.22 * camera.zoom()).clamp(1.3, 3.2) + if is_illuminated { 1.0 } else { 0.0 };
    let (out_x, out_y) = pin.outward_dir;
    // Perpendicular vector in world space.
    let (perp_x, perp_y) = (-out_y, out_x);

    let stub_len = 2.2;
    let base = WorldPoint::new(
        pin.connection_point.x + out_x * stub_len,
        pin.connection_point.y + out_y * stub_len,
    );
    paint_segment(
        world_to_screen(bounds, camera, pin.connection_point),
        world_to_screen(bounds, camera, base),
        stroke_px,
        color,
        window,
    );

    match kind {
        PowerSymbolKind::Ground => {
            // Classic 3 descending ground bars perpendicular to outward direction.
            let bars = [(0.0, 1.55), (0.85, 1.0), (1.70, 0.45)];
            for (offset, half_w) in bars {
                let bar_x = base.x + out_x * offset;
                let bar_y = base.y + out_y * offset;
                let a = WorldPoint::new(bar_x - perp_x * half_w, bar_y - perp_y * half_w);
                let b = WorldPoint::new(bar_x + perp_x * half_w, bar_y + perp_y * half_w);
                paint_segment(
                    world_to_screen(bounds, camera, a),
                    world_to_screen(bounds, camera, b),
                    stroke_px,
                    color,
                    window,
                );
            }
        }
        PowerSymbolKind::PositiveSupply | PowerSymbolKind::NegativeSupply => {
            // Crisp supply chevron / T-bar at the tip of the stub.
            let half_w = 1.35;
            let tip = WorldPoint::new(base.x + out_x * 1.15, base.y + out_y * 1.15);
            let left = WorldPoint::new(base.x - perp_x * half_w, base.y - perp_y * half_w);
            let right = WorldPoint::new(base.x + perp_x * half_w, base.y + perp_y * half_w);
            paint_polyline_stroke(
                bounds,
                camera,
                &[left, tip, right],
                stroke_px,
                color,
                window,
            );
            paint_segment(
                world_to_screen(bounds, camera, left),
                world_to_screen(bounds, camera, right),
                stroke_px,
                color,
                window,
            );
        }
    }

    if camera.zoom() >= 3.0 {
        let label_font = (camera.zoom() * 1.05).clamp(8.0, 13.0);
        let label_offset = if kind == PowerSymbolKind::Ground {
            3.1
        } else {
            2.4
        };
        let label_w = WorldPoint::new(base.x + out_x * label_offset, base.y + out_y * label_offset);
        let label_s = world_to_screen(bounds, camera, label_w);
        if out_x > 0.5 {
            paint_text(
                net_name,
                point(
                    label_s.x + px(2.0),
                    label_s.y - px(as_f32(label_font * 0.55)),
                ),
                label_font,
                color,
                FontWeight::SEMIBOLD,
                window,
                cx,
            );
        } else if out_x < -0.5 {
            paint_text_right_aligned(
                net_name,
                point(
                    label_s.x - px(2.0),
                    label_s.y - px(as_f32(label_font * 0.55)),
                ),
                label_font,
                color,
                FontWeight::SEMIBOLD,
                window,
                cx,
            );
        } else {
            paint_text_centered(
                net_name,
                point(label_s.x, label_s.y - px(as_f32(label_font * 0.55))),
                label_font,
                color,
                FontWeight::SEMIBOLD,
                window,
                cx,
            );
        }
    }
}

fn paint_no_connect_marker(
    bounds: Bounds<Pixels>,
    camera: Camera,
    at: WorldPoint,
    is_dimmed: bool,
    palette: &SchematicPalette,
    window: &mut Window,
) {
    let half = 1.05;
    let stroke_px = (0.28 * camera.zoom()).clamp(1.6, 3.6);
    let color = dim_color(palette.no_connect, is_dimmed);
    let tl = world_to_screen(bounds, camera, WorldPoint::new(at.x - half, at.y - half));
    let br = world_to_screen(bounds, camera, WorldPoint::new(at.x + half, at.y + half));
    let tr = world_to_screen(bounds, camera, WorldPoint::new(at.x + half, at.y - half));
    let bl = world_to_screen(bounds, camera, WorldPoint::new(at.x - half, at.y + half));

    paint_segment(tl, br, stroke_px, color, window);
    paint_segment(tr, bl, stroke_px, color, window);
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit rendering/mutation parameters kept flat without wrapper struct"
)]
fn paint_signal_net_stub(
    bounds: Bounds<Pixels>,
    camera: Camera,
    pin: &RenderedPin,
    net_name: &str,
    is_dimmed: bool,
    palette: &SchematicPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let font_size = (camera.zoom() * 0.95).clamp(8.0, 11.5);
    let color = dim_color(palette.net_label, is_dimmed);
    let offset_mm = 1.2;
    let anchor_w = WorldPoint::new(
        pin.connection_point.x + pin.outward_dir.0 * offset_mm,
        pin.connection_point.y + pin.outward_dir.1 * offset_mm,
    );
    let anchor_s = world_to_screen(bounds, camera, anchor_w);

    if pin.outward_dir.0 > 0.5 {
        paint_text(
            net_name,
            point(anchor_s.x, anchor_s.y - px(as_f32(font_size * 0.55))),
            font_size,
            color,
            FontWeight::NORMAL,
            window,
            cx,
        );
    } else if pin.outward_dir.0 < -0.5 {
        paint_text_right_aligned(
            net_name,
            point(anchor_s.x, anchor_s.y - px(as_f32(font_size * 0.55))),
            font_size,
            color,
            FontWeight::NORMAL,
            window,
            cx,
        );
    } else {
        paint_text_centered(
            net_name,
            point(anchor_s.x, anchor_s.y - px(as_f32(font_size * 0.55))),
            font_size,
            color,
            FontWeight::NORMAL,
            window,
            cx,
        );
    }
}

fn paint_polyline_stroke(
    bounds: Bounds<Pixels>,
    camera: Camera,
    points: &[WorldPoint],
    stroke_px: f64,
    color: Hsla,
    window: &mut Window,
) {
    if points.len() < 2 {
        return;
    }
    let mut builder = PathBuilder::stroke(px(as_f32(stroke_px)));
    builder.move_to(world_to_screen(bounds, camera, points[0]));
    for &pt in &points[1..] {
        builder.line_to(world_to_screen(bounds, camera, pt));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn paint_segment(
    a: Point<Pixels>,
    b: Point<Pixels>,
    stroke_px: f64,
    color: Hsla,
    window: &mut Window,
) {
    let mut builder = PathBuilder::stroke(px(as_f32(stroke_px)));
    builder.move_to(a);
    builder.line_to(b);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn shape_canvas_text(
    text: &str,
    font_size: f64,
    color: Hsla,
    weight: FontWeight,
    window: &mut Window,
) -> ShapedLine {
    let size_px = px(as_f32(font_size));
    let mut font = window.text_style().font();
    font.weight = weight;
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.to_owned().into(), size_px, &[run], None)
}

fn paint_text(
    text: &str,
    origin: Point<Pixels>,
    font_size: f64,
    color: Hsla,
    weight: FontWeight,
    window: &mut Window,
    cx: &mut App,
) {
    if text.is_empty() {
        return;
    }
    let line = shape_canvas_text(text, font_size, color, weight, window);
    let line_height = px(as_f32(font_size * 1.25));
    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
}

fn paint_text_centered(
    text: &str,
    center_top: Point<Pixels>,
    font_size: f64,
    color: Hsla,
    weight: FontWeight,
    window: &mut Window,
    cx: &mut App,
) {
    if text.is_empty() {
        return;
    }
    let line = shape_canvas_text(text, font_size, color, weight, window);
    let origin = point(center_top.x - line.width * 0.5, center_top.y);
    let line_height = px(as_f32(font_size * 1.25));
    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
}

fn paint_text_right_aligned(
    text: &str,
    right_top: Point<Pixels>,
    font_size: f64,
    color: Hsla,
    weight: FontWeight,
    window: &mut Window,
    cx: &mut App,
) {
    if text.is_empty() {
        return;
    }
    let line = shape_canvas_text(text, font_size, color, weight, window);
    let origin = point(right_top.x - line.width, right_top.y);
    let line_height = px(as_f32(font_size * 1.25));
    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
}

fn world_x_to_screen(bounds: Bounds<Pixels>, camera: Camera, wx: f64) -> Pixels {
    bounds.origin.x + px(as_f32((wx - camera.pan_x()) * camera.zoom()))
}

fn world_y_to_screen(bounds: Bounds<Pixels>, camera: Camera, wy: f64) -> Pixels {
    bounds.origin.y + px(as_f32((wy - camera.pan_y()) * camera.zoom()))
}

fn world_to_screen(bounds: Bounds<Pixels>, camera: Camera, pt: WorldPoint) -> Point<Pixels> {
    let (lx, ly) = camera.world_to_local(pt);
    point(
        bounds.origin.x + px(as_f32(lx)),
        bounds.origin.y + px(as_f32(ly)),
    )
}

fn world_rect_to_screen(bounds: Bounds<Pixels>, camera: Camera, rect: WorldRect) -> Bounds<Pixels> {
    let tl = world_to_screen(bounds, camera, WorldPoint::new(rect.min_x, rect.min_y));
    let br = world_to_screen(bounds, camera, WorldPoint::new(rect.max_x, rect.max_y));
    Bounds::new(
        tl,
        size((br.x - tl.x).max(px(0.0)), (br.y - tl.y).max(px(0.0))),
    )
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "grid/pixel coordinate values are bounded within target integer range"
)]
const fn as_f32(v: f64) -> f32 {
    v as f32
}
