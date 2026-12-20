//! Unit and integration tests for `netloom-gui` symbol geometry, deterministic pin
//! transforms, 35-part Envelope Follower U1 scene rendering, and ADR-0001 layout persistence.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use netloom_core::model::{
    AssemblyBucket, Circuit, Component, Pin, PinElectricalType, PinState, SheetLayout, Sourcing,
    Unit, UnitPlacement,
};
use netloom_core::persistence::CircuitStore;
use netloom_core::symbol::{
    FillType, PinGraphicStyle, Point, Stroke, SymbolDefinition, SymbolGraphic, SymbolLibrary,
    SymbolPin, SymbolUnit,
};
use netloom_gui::camera::Camera;
use netloom_gui::geometry::{
    SCHEMATIC_GRID_MM, WorldPoint, WorldRect, compute_unit_world_bounds, normalize_rotation_deg,
    rotate_step_90, snap_to_grid, tessellate_arc_local, tessellate_bezier_local,
    tessellate_circle_local, transform_local_point, transform_pin,
};
use netloom_gui::layout_state::LayoutState;
use netloom_gui::scene::{PowerSymbolKind, RenderedGraphic, SceneCache};
use netloom_gui::session::DocumentSession;
use tempfile::TempDir;

fn fixture_board_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml")
}

fn assert_approx(actual: f64, expected: f64, eps: f64) {
    assert!(
        (actual - expected).abs() <= eps,
        "expected {expected}, got {actual} (diff = {})",
        (actual - expected).abs()
    );
}

#[test]
fn tl074_pin_transforms_are_exact_across_all_rotations() {
    let loaded = DocumentSession::open(fixture_board_path()).expect("open U1 fixture");
    let tl074 = loaded
        .symbols
        .get("Amplifier_Operational:TL074")
        .expect("TL074 present in fixture lockfile");

    let unit1 = tl074.units.get(&1).expect("TL074 unit 1");
    let pin_out = unit1.pins.iter().find(|p| p.number == "1").expect("pin 1");
    let pin_neg = unit1.pins.iter().find(|p| p.number == "2").expect("pin 2");
    let pin_pos = unit1.pins.iter().find(|p| p.number == "3").expect("pin 3");

    assert_eq!(pin_pos.name, "+");
    assert_eq!(pin_neg.name, "-");

    let base = UnitPlacement {
        x: 100.0,
        y: 50.0,
        rotation_deg: 0,
        mirror_x: false,
        mirror_y: false,
    };

    // At 0°: + input (local -7.62, +2.54) is ABOVE - input (local -7.62, -2.54) in Y-down world space.
    let tp_pos_0 = transform_pin(pin_pos, base);
    let tp_neg_0 = transform_pin(pin_neg, base);
    let tp_out_0 = transform_pin(pin_out, base);

    assert_approx(tp_pos_0.connection_point.x, 92.38, 1e-9);
    assert_approx(tp_pos_0.connection_point.y, 47.46, 1e-9);
    assert_approx(tp_neg_0.connection_point.x, 92.38, 1e-9);
    assert_approx(tp_neg_0.connection_point.y, 52.54, 1e-9);
    assert!(
        tp_pos_0.connection_point.y < tp_neg_0.connection_point.y,
        "+ pin should be above - pin at 0 deg"
    );
    assert_approx(tp_out_0.connection_point.x, 107.62, 1e-9);
    assert_approx(tp_out_0.connection_point.y, 50.0, 1e-9);
    assert_approx(tp_out_0.body_point.x, 105.08, 1e-9);
    assert_approx(tp_out_0.inward_dir.0, -1.0, 1e-9);
    assert_approx(tp_out_0.outward_dir.0, 1.0, 1e-9);

    // At 90° CCW (Y-up -> Y-down): output pin (7.62, 0) moves to top (100.0, 42.38).
    let mut p = base;
    p.rotation_deg = rotate_step_90(p.rotation_deg);
    assert_eq!(p.rotation_deg, 90);
    let out_at_90 = transform_pin(pin_out, p);
    assert_approx(out_at_90.connection_point.x, 100.0, 1e-9);
    assert_approx(out_at_90.connection_point.y, 42.38, 1e-9);
    assert_approx(out_at_90.inward_dir.0, 0.0, 1e-9);
    assert_approx(out_at_90.inward_dir.1, 1.0, 1e-9);

    // At 180°: output pin moves to left (92.38, 50.0).
    p.rotation_deg = rotate_step_90(p.rotation_deg);
    assert_eq!(p.rotation_deg, 180);
    let out_at_180 = transform_pin(pin_out, p);
    assert_approx(out_at_180.connection_point.x, 92.38, 1e-9);
    assert_approx(out_at_180.connection_point.y, 50.0, 1e-9);

    // At 270°: output pin moves to bottom (100.0, 57.62).
    p.rotation_deg = rotate_step_90(p.rotation_deg);
    assert_eq!(p.rotation_deg, 270);
    let out_at_270 = transform_pin(pin_out, p);
    assert_approx(out_at_270.connection_point.x, 100.0, 1e-9);
    assert_approx(out_at_270.connection_point.y, 57.62, 1e-9);

    // 4th rotation returns identically to 0° with zero floating-point drift.
    p.rotation_deg = rotate_step_90(p.rotation_deg);
    assert_eq!(p.rotation_deg, 0);
    assert_eq!(transform_pin(pin_out, p), tp_out_0);
    assert_eq!(transform_pin(pin_pos, p), tp_pos_0);
    assert_eq!(transform_pin(pin_neg, p), tp_neg_0);

    // Unit 5 (power pins V+ and V-) has no body polyline but still produces a clickable bbox.
    let unit5 = tl074.units.get(&5).expect("TL074 unit 5");
    let v_pos = unit5.pins.iter().find(|p| p.number == "4").expect("pin 4");
    let v_neg = unit5
        .pins
        .iter()
        .find(|p| p.number == "11")
        .expect("pin 11");
    assert_eq!(v_pos.name, "V+");
    assert_eq!(v_neg.name, "V-");
    let u5_bounds = compute_unit_world_bounds(Some(tl074), 5, base);
    assert_approx(u5_bounds.width(), 5.08, 1e-9);
    assert_approx(u5_bounds.height(), 15.24, 1e-9);
}

#[test]
fn arc_circle_bezier_and_mirror_geometry_math() {
    // 3-point semicircle centered at (0, 0) with radius 5.0 passing through (5,0), (0,5), (-5,0).
    let arc_pts = tessellate_arc_local(
        Point { x: 5.0, y: 0.0 },
        Point { x: 0.0, y: 5.0 },
        Point { x: -5.0, y: 0.0 },
        16,
    );
    assert_eq!(arc_pts.len(), 17);
    assert_approx(arc_pts[0].x, 5.0, 1e-9);
    assert_approx(arc_pts[0].y, 0.0, 1e-9);
    assert_approx(arc_pts[8].x, 0.0, 1e-9);
    assert_approx(arc_pts[8].y, 5.0, 1e-9);
    assert_approx(arc_pts[16].x, -5.0, 1e-9);
    assert_approx(arc_pts[16].y, 0.0, 1e-9);
    for pt in &arc_pts {
        assert_approx(pt.x.hypot(pt.y), 5.0, 1e-9);
    }

    // Collinear arc falls back cleanly to 3 points without NaN.
    let col = tessellate_arc_local(
        Point { x: 0.0, y: 0.0 },
        Point { x: 2.0, y: 0.0 },
        Point { x: 4.0, y: 0.0 },
        8,
    );
    assert_eq!(col.len(), 3);

    // Circle tessellation produces closed loop on radius.
    let circle = tessellate_circle_local(Point { x: 1.0, y: -2.0 }, 3.0, 24);
    assert_eq!(circle.len(), 25);
    assert_approx(circle[0].x, circle[24].x, 1e-9);
    assert_approx(circle[0].y, circle[24].y, 1e-9);

    // Cubic bezier endpoints match control endpoints.
    let bez = tessellate_bezier_local(
        &[
            Point { x: 0.0, y: 0.0 },
            Point { x: 1.0, y: 4.0 },
            Point { x: 3.0, y: 4.0 },
            Point { x: 4.0, y: 0.0 },
        ],
        10,
    );
    assert_eq!(bez.len(), 11);
    assert_approx(bez[0].x, 0.0, 1e-9);
    assert_approx(bez[10].x, 4.0, 1e-9);
    assert!(bez[5].y > 2.5);

    // Mirror flags negate local axes deterministically.
    let p_mx = transform_local_point(
        Point { x: 3.0, y: 2.0 },
        UnitPlacement {
            x: 10.0,
            y: 20.0,
            rotation_deg: 0,
            mirror_x: true,
            mirror_y: false,
        },
    );
    assert_approx(p_mx.x, 7.0, 1e-9);
    assert_approx(p_mx.y, 18.0, 1e-9);

    assert_eq!(normalize_rotation_deg(-90), 270);
    assert_eq!(normalize_rotation_deg(450), 90);
    assert_approx(snap_to_grid(2.6, SCHEMATIC_GRID_MM), 2.54, 1e-9);
    assert_approx(snap_to_grid(-0.1, SCHEMATIC_GRID_MM), 0.0, 1e-9);
}

#[test]
fn scene_renders_all_kicad_graphic_primitive_kinds() {
    let mut def = SymbolDefinition {
        symbol_id: "Test:AllPrimitives".to_owned(),
        power_scope: None,
        in_bom: true,
        on_board: true,
        pin_names_offset: Some(0.508),
        pin_names_hide: false,
        pin_numbers_hide: false,
        properties: BTreeMap::new(),
        shared_graphics: vec![SymbolGraphic::Rectangle {
            start: Point { x: -4.0, y: 4.0 },
            end: Point { x: 4.0, y: -4.0 },
            stroke: Stroke::default(),
            fill: FillType::Background,
        }],
        shared_pins: Vec::new(),
        units: BTreeMap::new(),
    };

    def.units.insert(
        1,
        SymbolUnit {
            unit_number: 1,
            body_style: 1,
            graphics: vec![
                SymbolGraphic::Polyline {
                    points: vec![Point { x: -2.0, y: 0.0 }, Point { x: 2.0, y: 0.0 }],
                    stroke: Stroke::default(),
                    fill: FillType::None,
                },
                SymbolGraphic::Circle {
                    center: Point { x: 0.0, y: 0.0 },
                    radius: 1.5,
                    stroke: Stroke::default(),
                    fill: FillType::None,
                },
                SymbolGraphic::Arc {
                    start: Point { x: -2.0, y: 1.0 },
                    mid: Point { x: 0.0, y: 3.0 },
                    end: Point { x: 2.0, y: 1.0 },
                    stroke: Stroke::default(),
                    fill: FillType::None,
                },
                SymbolGraphic::Bezier {
                    points: vec![
                        Point { x: -2.0, y: -1.0 },
                        Point { x: 0.0, y: -3.0 },
                        Point { x: 2.0, y: -1.0 },
                    ],
                    stroke: Stroke::default(),
                    fill: FillType::None,
                },
                SymbolGraphic::Text {
                    text: "IC".to_owned(),
                    at: Point { x: 0.0, y: 0.0 },
                    angle: 0.0,
                    font_size: (1.27, 1.27),
                },
            ],
            pins: vec![SymbolPin {
                number: "1".to_owned(),
                name: "IN".to_owned(),
                electrical_type: PinElectricalType::Input,
                graphic_style: PinGraphicStyle("inverted".to_owned()),
                at: Point { x: -6.54, y: 0.0 },
                angle: 0.0,
                length: 2.54,
                hide: false,
            }],
        },
    );

    let mut lib = SymbolLibrary::new();
    lib.insert(def);

    let mut circuit = Circuit::new("primitives_test");
    let mut pin = Pin::new("1", "IN", PinElectricalType::Input);
    pin.state = PinState::NoConnect;
    let unit = Unit::new(1, None, None, vec![pin]);
    let unit_id = unit.id.clone();
    circuit.components.push(Component::new(
        "U1",
        "Test:AllPrimitives",
        "TEST",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit],
    ));

    let layout = SheetLayout::default();
    let scene = SceneCache::build(&circuit, &lib, &layout, 1);
    assert_eq!(scene.units.len(), 1);
    assert_eq!(scene.no_connect_count, 1);
    let u = &scene.units[scene.unit_index[&unit_id]];
    assert!(!u.missing_symbol);
    assert_eq!(u.graphics.len(), 6);
    assert!(matches!(u.graphics[5], RenderedGraphic::Text { .. }));
    assert_eq!(u.pins.len(), 1);
    assert_eq!(u.pins[0].name, "IN");
    assert_eq!(u.pins[0].graphic_style, "inverted");
}

#[test]
fn envelope_follower_u1_fixture_renders_all_units_power_rails_and_no_connect() {
    let loaded = DocumentSession::open(fixture_board_path()).expect("open U1 fixture");
    let scene = SceneCache::build(
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        loaded.layout_state.version(),
    );

    assert_eq!(loaded.circuit().components.len(), 35);
    assert_eq!(scene.units.len(), 39);
    assert_eq!(scene.blocks.len(), 5);
    assert!(
        scene.units.iter().all(|u| !u.missing_symbol),
        "all 35 components must resolve in envelope_follower_u1.symbols.kicad_sym"
    );

    // Verify TL074 units A-D have + and - pin names and unit E has V+ / V- on +/-12V power rails.
    let u1a = scene
        .units
        .iter()
        .find(|u| u.display_refdes == "U1A")
        .expect("U1A present");
    assert!(
        u1a.pins
            .iter()
            .any(|p| p.number == "3" && p.name == "+" && !p.hide_name)
    );
    assert!(
        u1a.pins
            .iter()
            .any(|p| p.number == "2" && p.name == "-" && !p.hide_name)
    );

    let u1e = scene
        .units
        .iter()
        .find(|u| u.display_refdes == "U1E")
        .expect("U1E present");
    let p4 = u1e
        .pins
        .iter()
        .find(|p| p.number == "4")
        .expect("U1E pin 4");
    let p11 = u1e
        .pins
        .iter()
        .find(|p| p.number == "11")
        .expect("U1E pin 11");
    assert_eq!(p4.name, "V+");
    assert_eq!(p11.name, "V-");
    assert_eq!(
        p4.power_rail.as_ref(),
        Some(&("+12V".to_owned(), PowerSymbolKind::PositiveSupply))
    );
    assert_eq!(
        p11.power_rail.as_ref(),
        Some(&("-12V".to_owned(), PowerSymbolKind::NegativeSupply))
    );

    // Verify GND power rail attachments and explicit No-Connect marker on J2.TN.
    assert!(scene.power_rail_pin_count >= 10);
    assert_eq!(scene.no_connect_count, 1);
    let j2 = scene
        .units
        .iter()
        .find(|u| u.refdes == "J2")
        .expect("J2 present");
    assert!(
        j2.pins
            .iter()
            .any(|p| p.number == "TN" && matches!(p.state, PinState::NoConnect))
    );

    // Hit-testing and marquee selection work on auto-laid-out fixture.
    let center = u1a.bounds.center();
    assert_eq!(scene.hit_test_unit(center), Some(u1a.unit_id.as_str()));
    let all_in_world = scene.units_in_rect(scene.world_bounds);
    assert_eq!(all_in_world.len(), 39);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn layout_edit_and_atomic_save_leave_circuit_yaml_byte_identical() {
    let dir = TempDir::new().expect("temp dir");
    let src_dir = fixture_board_path()
        .parent()
        .expect("fixture dir")
        .to_path_buf();
    let dst_circuit = dir.path().join("board.circuit.yaml");
    let dst_symbols = dir.path().join("board.symbols.kicad_sym");
    let dst_layout = dir.path().join("board.layout.yaml");

    fs::copy(
        src_dir.join("envelope_follower_u1.circuit.yaml"),
        &dst_circuit,
    )
    .expect("copy circuit.yaml");
    fs::copy(
        src_dir.join("envelope_follower_u1.symbols.kicad_sym"),
        &dst_symbols,
    )
    .expect("copy symbols.kicad_sym");

    let circuit_bytes_before = fs::read(&dst_circuit).expect("read circuit bytes");
    let symbols_bytes_before = fs::read(&dst_symbols).expect("read symbols bytes");
    assert!(!dst_layout.exists());

    let mut loaded = DocumentSession::open(&dst_circuit).expect("open temp board");
    assert!(!loaded.layout_state.is_dirty());

    // Pick two units (U1A and U1B) for grouped move + rotate tests.
    let first_unit_id = loaded.circuit().components[0].units[0].id.clone();
    let second_unit_id = loaded.circuit().components[0].units[1].id.clone();
    let first_before = loaded
        .layout_state
        .placement(&first_unit_id)
        .expect("U1A placement");
    let second_before = loaded
        .layout_state
        .placement(&second_unit_id)
        .expect("U1B placement");

    // Grouped move preserves relative offset and snaps to 1.27 mm grid.
    let before_drag = loaded.layout_state.snapshot();
    assert!(loaded.layout_state.set_unit_positions_snapped([
        (
            first_unit_id.as_str(),
            first_before.x + 12.7,
            first_before.y - 5.08,
        ),
        (
            second_unit_id.as_str(),
            second_before.x + 12.7,
            second_before.y - 5.08,
        ),
    ]));
    loaded.commit_layout_drag(before_drag);
    assert!(loaded.layout_state.is_dirty());
    let first_after = loaded
        .layout_state
        .placement(&first_unit_id)
        .expect("U1A moved");
    let second_after = loaded
        .layout_state
        .placement(&second_unit_id)
        .expect("U1B moved");
    assert_approx(first_after.x - first_before.x, 12.7, 1e-9);
    assert_approx(first_after.y - first_before.y, -5.08, 1e-9);
    assert_approx(
        second_after.x - first_after.x,
        second_before.x - first_before.x,
        1e-9,
    );
    assert_approx(
        second_after.y - first_after.y,
        second_before.y - first_before.y,
        1e-9,
    );

    // Rotate selected units by 90° through DocumentSession (unified undo).
    assert!(loaded.rotate_units(&[first_unit_id.clone(), second_unit_id.clone()]));
    assert_eq!(
        loaded
            .layout_state
            .placement(&first_unit_id)
            .unwrap()
            .rotation_deg,
        90
    );
    assert_eq!(
        loaded
            .layout_state
            .placement(&second_unit_id)
            .unwrap()
            .rotation_deg,
        90
    );

    // Undo and redo round-trip through DocumentSession::undo_history.
    assert!(loaded.undo().is_some());
    assert_eq!(
        loaded
            .layout_state
            .placement(&first_unit_id)
            .unwrap()
            .rotation_deg,
        0
    );
    assert!(loaded.redo().is_some());
    assert_eq!(
        loaded
            .layout_state
            .placement(&first_unit_id)
            .unwrap()
            .rotation_deg,
        90
    );

    // Save (Cmd+S equivalent) writes <board>.layout.yaml atomically and clears dirty flag.
    loaded
        .layout_state
        .save(&loaded.store)
        .expect("atomic save layout.yaml");
    assert!(!loaded.layout_state.is_dirty());
    assert!(dst_layout.exists());

    // ADR-0001 invariant: <board>.circuit.yaml and <board>.symbols.kicad_sym are byte-for-byte untouched.
    assert_eq!(
        fs::read(&dst_circuit).expect("read circuit after"),
        circuit_bytes_before
    );
    assert_eq!(
        fs::read(&dst_symbols).expect("read symbols after"),
        symbols_bytes_before
    );

    // Re-loading from disk preserves exact placements and rotations.
    let store = CircuitStore::new(&dst_circuit);
    let reloaded_layout = store
        .load_layout()
        .expect("load layout")
        .expect("layout exists");
    assert_eq!(reloaded_layout, *loaded.layout_state.layout());

    let reopened = DocumentSession::open(&dst_circuit).expect("reopen board");
    assert_eq!(
        reopened.layout_state.placement(&first_unit_id).unwrap(),
        loaded.layout_state.placement(&first_unit_id).unwrap()
    );
    assert_eq!(
        reopened.layout_state.placement(&second_unit_id).unwrap(),
        loaded.layout_state.placement(&second_unit_id).unwrap()
    );

    // Also verify LayoutState::from_circuit preserves partial existing layouts.
    let mut partial = SheetLayout::default();
    partial.units.insert(first_unit_id.clone(), first_after);
    let merged = LayoutState::from_circuit(loaded.circuit(), Some(partial));
    assert_eq!(merged.placement(&first_unit_id).unwrap(), first_after);
    assert_eq!(merged.layout().units.len(), 39);
}

#[test]
fn camera_projection_and_focal_zoom_invariants() {
    let mut cam = Camera::default();
    let world_pt = WorldPoint::new(42.5, -18.25);
    let (lx, ly) = cam.world_to_local(world_pt);
    let roundtrip = cam.local_to_world(lx, ly);
    assert_approx(roundtrip.x, world_pt.x, 1e-9);
    assert_approx(roundtrip.y, world_pt.y, 1e-9);

    // Zooming around an anchor keeps the world point under the anchor fixed.
    let anchor_x = 320.0;
    let anchor_y = 240.0;
    let world_before = cam.local_to_world(anchor_x, anchor_y);
    cam.zoom_at(anchor_x, anchor_y, 1.35).expect("zoom_at");
    let world_after = cam.local_to_world(anchor_x, anchor_y);
    assert_approx(world_after.x, world_before.x, 1e-9);
    assert_approx(world_after.y, world_before.y, 1e-9);

    // Fit world centers and frames the bounds inside the viewport.
    let bounds = WorldRect::new(0.0, 0.0, 200.0, 120.0);
    cam.fit_world(bounds, 1440.0, 900.0).expect("fit_world");
    let (cx, cy) = cam.world_to_local(bounds.center());
    assert_approx(cx, 720.0, 1e-6);
    assert_approx(cy, 450.0, 1e-6);
}
