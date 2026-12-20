//! Automated verification tests for Issue #8:
//! - Cached obstacle-avoiding orthogonal A* wire router (strict no-overlap, zero pin/body overlaps)
//! - Incremental cache invalidation on Unit move, rotate, and obstacle collision
//! - Corner minimap bidirectional camera ↔ viewport rectangle synchronization
//! - Click-to-select (Component/Unit/Pin), click-to-illuminate Nets, dimming, and Esc clear
//!   on `fixtures/envelope-follower-u1/`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use netloom_core::model::{
    AssemblyBucket, Circuit, Component, Net, Pin, PinElectricalType, PinState, SheetLayout,
    Sourcing, Unit, UnitPlacement,
};
use netloom_core::symbol::{
    FillType, PinGraphicStyle, Point, Stroke, SymbolDefinition, SymbolGraphic, SymbolLibrary,
    SymbolPin, SymbolUnit,
};
use netloom_gui::camera::Camera;
use netloom_gui::geometry::WorldPoint;
use netloom_gui::minimap::{MINIMAP_HEIGHT_PX, MINIMAP_WIDTH_PX, MinimapTransform};
use netloom_gui::router::WireSegment;
use netloom_gui::scene::SceneCache;
use netloom_gui::selection::{HitTarget, SelectionState};
use netloom_gui::session::DocumentSession;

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

fn segments_overlap_collinearly(a: WireSegment, b: WireSegment) -> bool {
    const EPS: f64 = 1e-4;
    if a.is_horizontal() && b.is_horizontal() && (a.start.y - b.start.y).abs() < EPS {
        let a0 = a.start.x.min(a.end.x);
        let a1 = a.start.x.max(a.end.x);
        let b0 = b.start.x.min(b.end.x);
        let b1 = b.start.x.max(b.end.x);
        return a0.max(b0) + EPS < a1.min(b1);
    }
    if a.is_vertical() && b.is_vertical() && (a.start.x - b.start.x).abs() < EPS {
        let a0 = a.start.y.min(a.end.y);
        let a1 = a.start.y.max(a.end.y);
        let b0 = b.start.y.min(b.end.y);
        let b1 = b.start.y.max(b.end.y);
        return a0.max(b0) + EPS < a1.min(b1);
    }
    false
}

/// Asserts all strict no-overlap routing invariants on a `SceneCache`.
fn assert_strict_no_overlap_invariants(scene: &SceneCache) {
    assert!(
        !scene.routes.nets.is_empty(),
        "expected at least one routed signal Net"
    );

    let routed_list: Vec<_> = scene.routes.nets.values().collect();

    for routed in &routed_list {
        assert!(
            !routed.segments.is_empty(),
            "routed net {} must have at least one segment",
            routed.net_name
        );

        // 1. Every segment is strictly horizontal or vertical.
        for seg in &routed.segments {
            assert!(
                seg.is_orthogonal(),
                "non-orthogonal segment in net {}: {:?}",
                routed.net_name,
                seg
            );
        }

        // 2. Every Pin endpoint of the Net is touched by at least one segment.
        for ep in &routed.endpoints {
            let touched = routed
                .segments
                .iter()
                .any(|seg| seg.distance_to_point(ep.connection_point) < 0.05);
            assert!(
                touched,
                "endpoint {}.{} of net {} at {:?} is not touched by any routed segment",
                ep.unit_id, ep.pin_number, routed.net_name, ep.connection_point
            );
        }

        // 3. Zero wire-to-symbol-body overlaps and zero wire-to-unrelated-pin overlaps.
        for unit in &scene.units {
            for seg in &routed.segments {
                assert!(
                    !seg.intersects_rect_strict_interior(unit.body_bounds, 0.05),
                    "net {} segment {:?} overlaps body of {} ({:?})",
                    routed.net_name,
                    seg,
                    unit.display_refdes,
                    unit.body_bounds
                );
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
                for seg in &routed.segments {
                    assert!(
                        seg.distance_to_point(pin.connection_point) > 0.05,
                        "net {} segment {:?} overlaps unrelated pin {}.{} at {:?}",
                        routed.net_name,
                        seg,
                        unit.display_refdes,
                        pin.number,
                        pin.connection_point
                    );
                }
            }
        }
    }

    // 4. Zero collinear wire-on-wire overlap between distinct Nets.
    for (i, net_a) in routed_list.iter().enumerate() {
        for net_b in &routed_list[(i + 1)..] {
            for seg_a in &net_a.segments {
                for seg_b in &net_b.segments {
                    assert!(
                        !segments_overlap_collinearly(*seg_a, *seg_b),
                        "collinear overlap between net {} ({:?}) and net {} ({:?})",
                        net_a.net_name,
                        seg_a,
                        net_b.net_name,
                        seg_b
                    );
                }
            }
        }
    }
}

fn make_box_symbol(symbol_id: &str) -> SymbolDefinition {
    let mut def = SymbolDefinition {
        symbol_id: symbol_id.to_owned(),
        power_scope: None,
        in_bom: true,
        on_board: true,
        pin_names_offset: Some(0.508),
        pin_names_hide: false,
        pin_numbers_hide: false,
        properties: BTreeMap::new(),
        shared_graphics: vec![SymbolGraphic::Rectangle {
            start: Point { x: -3.81, y: 3.81 },
            end: Point { x: 3.81, y: -3.81 },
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
            graphics: Vec::new(),
            pins: vec![
                SymbolPin {
                    number: "1".to_owned(),
                    name: "L".to_owned(),
                    electrical_type: PinElectricalType::Passive,
                    graphic_style: PinGraphicStyle("line".to_owned()),
                    at: Point { x: -6.35, y: 0.0 },
                    angle: 0.0,
                    length: 2.54,
                    hide: false,
                },
                SymbolPin {
                    number: "2".to_owned(),
                    name: "R".to_owned(),
                    electrical_type: PinElectricalType::Passive,
                    graphic_style: PinGraphicStyle("line".to_owned()),
                    at: Point { x: 6.35, y: 0.0 },
                    angle: 180.0,
                    length: 2.54,
                    hide: false,
                },
            ],
        },
    );
    def
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "distinct geometric/domain test variables with conventional short names"
)]
fn astar_routes_orthogonally_around_intervening_obstacle_body() {
    let mut lib = SymbolLibrary::new();
    lib.insert(make_box_symbol("Test:Box"));

    let mut circuit = Circuit::new("obstacle_test");
    circuit.nets.push(Net::new("NET_SIG", None));

    // Unit A on left (x=0), Unit B blocking directly in the middle (x=25.4), Unit C on right (x=50.8).
    let mut pin_a2 = Pin::new("2", "R", PinElectricalType::Passive);
    pin_a2.state = PinState::Connected {
        net: "NET_SIG".to_owned(),
    };
    let unit_a = Unit::new(
        1,
        None,
        None,
        vec![Pin::new("1", "L", PinElectricalType::Passive), pin_a2],
    );
    let unit_a_id = unit_a.id.clone();

    let unit_b = Unit::new(
        1,
        None,
        None,
        vec![
            Pin::new("1", "L", PinElectricalType::Passive),
            Pin::new("2", "R", PinElectricalType::Passive),
        ],
    );
    let unit_b_id = unit_b.id.clone();

    let mut pin_c1 = Pin::new("1", "L", PinElectricalType::Passive);
    pin_c1.state = PinState::Connected {
        net: "NET_SIG".to_owned(),
    };
    let unit_c = Unit::new(
        1,
        None,
        None,
        vec![pin_c1, Pin::new("2", "R", PinElectricalType::Passive)],
    );
    let unit_c_id = unit_c.id.clone();

    circuit.components.push(Component::new(
        "U1",
        "Test:Box",
        "A",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit_a],
    ));
    circuit.components.push(Component::new(
        "U2",
        "Test:Box",
        "BLOCKER",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit_b],
    ));
    circuit.components.push(Component::new(
        "U3",
        "Test:Box",
        "C",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit_c],
    ));

    let mut layout = SheetLayout::default();
    for (id, x) in [
        (unit_a_id, 0.0),
        (unit_b_id.clone(), 25.4),
        (unit_c_id, 50.8),
    ] {
        layout.units.insert(
            id,
            UnitPlacement {
                x,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
    }

    let scene = SceneCache::build(&circuit, &lib, &layout, 1);
    assert_strict_no_overlap_invariants(&scene);

    let routed = scene.routes.nets.get("NET_SIG").expect("NET_SIG routed");
    // Because U2 sits directly on y = 0 between U1.2 and U3.1, the route must detour around U2
    // (requiring at least 3 segments, never a single straight line through U2).
    assert!(
        routed.segments.len() >= 3,
        "expected orthogonal detour around U2, got {} segments: {:?}",
        routed.segments.len(),
        routed.segments
    );

    let blocker = &scene.units[scene.unit_index[&unit_b_id]];
    for seg in &routed.segments {
        assert!(!seg.intersects_rect_strict_interior(blocker.body_bounds, 0.05));
    }
}

#[test]
fn envelope_follower_u1_routes_all_signal_nets_with_zero_overlaps() {
    let loaded = DocumentSession::open(fixture_board_path()).expect("open U1 fixture");
    let scene = SceneCache::build(
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        loaded.layout_state.version(),
    );

    // Power rails render as local rail symbols and are not routed as board-wide wires.
    assert!(!scene.routes.nets.contains_key("GND"));
    assert!(!scene.routes.nets.contains_key("+12V"));
    assert!(!scene.routes.nets.contains_key("-12V"));

    // Key multi-pin signal nets on the Envelope Follower U1 fixture are routed.
    assert!(scene.routes.nets.contains_key("NET_PREAMP_OUT"));
    assert!(scene.routes.nets.contains_key("NET_U1A_INV"));
    assert!(scene.routes.nets.contains_key("NET_RECT_OUT"));
    assert!(scene.routes.nets.len() >= 10);

    assert_strict_no_overlap_invariants(&scene);
}

#[test]
fn incremental_cache_invalidation_reroutes_only_affected_nets_on_move_and_rotate() {
    let mut loaded = DocumentSession::open(fixture_board_path()).expect("open U1 fixture");
    let v1 = loaded.layout_state.version();
    let scene_v1 = SceneCache::build(
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        v1,
    );

    let u1a_id = scene_v1
        .units
        .iter()
        .find(|u| u.display_refdes == "U1A")
        .expect("U1A")
        .unit_id
        .clone();

    // 1. Move U1A by a small delta: only U1A's nets (and any newly collided net) should re-route.
    let u1a_pos = loaded
        .layout_state
        .placement(&u1a_id)
        .expect("U1A placement");
    assert!(loaded.layout_state.set_unit_positions_snapped([(
        u1a_id.as_str(),
        u1a_pos.x + 5.08,
        u1a_pos.y - 2.54,
    )]));
    let v2 = loaded.layout_state.version();
    assert!(v2 > v1);

    let scene_v2 = SceneCache::rebuild_incremental(
        &scene_v1,
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        v2,
    );

    assert!(
        scene_v2.routes.stats.cache_hits > 0,
        "unaffected nets should be preserved from cache on U1A move"
    );
    assert!(
        scene_v2
            .routes
            .stats
            .rerouted_nets
            .contains(&"NET_PREAMP_OUT".to_owned()),
        "NET_PREAMP_OUT attached to U1A must be invalidated"
    );
    assert_eq!(scene_v2.routes.nets["NET_PREAMP_OUT"].route_version, v2);
    // An unrelated net in another block (e.g. NET_RECT_OUT on U1C/U1D) stays cached at v1.
    assert_eq!(scene_v2.routes.nets["NET_RECT_OUT"].route_version, v1);
    assert_strict_no_overlap_invariants(&scene_v2);

    // 2. Rotate U1A by 90 degrees: U1A's nets re-route again while unaffected nets remain at v1.
    assert!(loaded.layout_state.rotate_units(&[u1a_id]));
    let v3 = loaded.layout_state.version();
    let scene_v3 = SceneCache::rebuild_incremental(
        &scene_v2,
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        v3,
    );

    assert!(scene_v3.routes.stats.cache_hits > 0);
    assert_eq!(scene_v3.routes.nets["NET_PREAMP_OUT"].route_version, v3);
    assert_eq!(scene_v3.routes.nets["NET_RECT_OUT"].route_version, v1);
    assert_strict_no_overlap_invariants(&scene_v3);
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "distinct geometric/domain test variables with conventional short names"
)]
fn minimap_transform_synchronizes_bidirectionally_with_camera() {
    let loaded = DocumentSession::open(fixture_board_path()).expect("open U1 fixture");
    let scene = SceneCache::build(
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        loaded.layout_state.version(),
    );

    let mm_w = f64::from(MINIMAP_WIDTH_PX);
    let mm_h = f64::from(MINIMAP_HEIGHT_PX);
    let xform = MinimapTransform::try_new(scene.world_bounds, mm_w, mm_h).expect("valid minimap");

    // World <-> minimap local round-trip.
    let sample = scene.world_bounds.center();
    let (mx, my) = xform.world_to_local(sample);
    let roundtrip = xform.local_to_world(mx, my).expect("finite roundtrip");
    assert_approx(roundtrip.x, sample.x, 1e-9);
    assert_approx(roundtrip.y, sample.y, 1e-9);

    // Bidirectional sync: dragging/clicking on minimap centers main camera on that world point,
    // and projecting the camera viewport back into the minimap centers the viewport rectangle there.
    let canvas_w = 1440.0;
    let canvas_h = 900.0;
    let mut camera = Camera::try_new(0.0, 0.0, 12.0).expect("valid camera");

    let click_mx = mm_w * 0.65;
    let click_my = mm_h * 0.35;
    xform
        .center_camera_at(click_mx, click_my, &mut camera, canvas_w, canvas_h)
        .expect("center camera");

    let (vx, vy, vw, vh) = xform
        .viewport_rect_local(camera, canvas_w, canvas_h)
        .expect("viewport rect");
    let rect_center_x = vx + vw * 0.5;
    let rect_center_y = vy + vh * 0.5;
    assert_approx(rect_center_x, click_mx, 1.5);
    assert_approx(rect_center_y, click_my, 1.5);

    // Zooming in shrinks the viewport rectangle on the minimap.
    let mut zoomed_cam = camera;
    zoomed_cam
        .zoom_at(canvas_w * 0.5, canvas_h * 0.5, 2.0)
        .expect("zoom_at");
    let (_, _, vw_zoomed, vh_zoomed) = xform
        .viewport_rect_local(zoomed_cam, canvas_w, canvas_h)
        .expect("zoomed viewport rect");
    assert!(vw_zoomed < vw);
    assert!(vh_zoomed < vh);
}

#[test]
fn hit_testing_and_selection_state_transitions_on_multi_unit_fixture() {
    let loaded = DocumentSession::open(fixture_board_path()).expect("open U1 fixture");
    let scene = SceneCache::build(
        loaded.circuit(),
        &loaded.symbols,
        loaded.layout_state.layout(),
        loaded.layout_state.version(),
    );

    let u1a = scene
        .units
        .iter()
        .find(|u| u.display_refdes == "U1A")
        .expect("U1A");
    let u1d = scene
        .units
        .iter()
        .find(|u| u.display_refdes == "U1D")
        .expect("U1D");
    let u1e = scene
        .units
        .iter()
        .find(|u| u.display_refdes == "U1E")
        .expect("U1E");

    let mut sel = SelectionState::default();
    assert!(sel.is_empty());

    // 1. Clicking U1A body selects U1A Unit and its owning Component (U1).
    let body_hit = scene.hit_test(u1a.body_bounds.center(), 1.5, 1.2);
    assert_eq!(
        body_hit,
        Some(HitTarget::Unit {
            unit_id: u1a.unit_id.clone(),
            component_id: u1a.component_id.clone(),
        })
    );
    sel.apply_click(body_hit, false);
    assert!(sel.is_unit_selected(&u1a.unit_id));
    assert_eq!(sel.selected_component(), Some(u1a.component_id.as_str()));
    assert!(sel.selected_pin.is_none());
    assert!(sel.illuminated_net.is_none());

    // 2. Clicking U1A Pin 3 ("+") selects the Pin, its Unit/Component, AND illuminates its Net.
    let pin3 = u1a
        .pins
        .iter()
        .find(|p| p.number == "3")
        .expect("U1A pin 3");
    let pin_hit = scene.hit_test(pin3.connection_point, 1.5, 1.2);
    assert!(matches!(pin_hit, Some(HitTarget::Pin(ref p)) if p.pin_number == "3"));
    sel.apply_click(pin_hit, false);
    assert_eq!(
        sel.selected_pin.as_ref().map(|p| p.pin_number.as_str()),
        Some("3")
    );
    assert_eq!(sel.illuminated_net.as_deref(), Some("NET_U1A_POS"));
    assert!(!sel.should_dim_unit(u1a));
    assert!(sel.should_dim_unit(u1d));
    assert!(sel.should_dim_net("NET_RECT_OUT"));
    assert!(!sel.should_dim_net("NET_U1A_POS"));

    // 3. Clicking a routed Net wire segment illuminates that Net and dims unrelated clutter.
    let rect_out = &scene.routes.nets["NET_RECT_OUT"];
    let mid_seg = rect_out
        .segments
        .iter()
        .max_by(|a, b| {
            a.start
                .distance_to(a.end)
                .total_cmp(&b.start.distance_to(b.end))
        })
        .expect("at least one segment");
    let wire_pt = WorldPoint::new(
        f64::midpoint(mid_seg.start.x, mid_seg.end.x),
        f64::midpoint(mid_seg.start.y, mid_seg.end.y),
    );
    let wire_hit = scene.hit_test(wire_pt, 0.8, 1.5);
    assert_eq!(
        wire_hit,
        Some(HitTarget::Net {
            net_name: "NET_RECT_OUT".to_owned(),
        })
    );
    sel.apply_click(wire_hit, false);
    assert_eq!(sel.illuminated_net.as_deref(), Some("NET_RECT_OUT"));
    assert!(sel.selected_pin.is_none());
    assert!(!sel.has_selected_units());
    // U1D is connected to NET_RECT_OUT so it stays bright; U1A is dimmed.
    assert!(!sel.should_dim_unit(u1d));
    assert!(sel.should_dim_unit(u1a));

    // 4. Clicking a Power Rail pin (U1E Pin 4 "+12V") illuminates the "+12V" Power Rail net.
    let p4 = u1e
        .pins
        .iter()
        .find(|p| p.number == "4")
        .expect("U1E pin 4");
    let rail_hit = scene.hit_test(p4.connection_point, 1.5, 1.2);
    sel.apply_click(rail_hit, false);
    assert_eq!(sel.illuminated_net.as_deref(), Some("+12V"));
    assert!(!sel.should_dim_unit(u1e));

    // 5. Pressing Esc clears all active selection and Net illumination cleanly.
    sel.clear();
    assert!(sel.is_empty());
    assert!(!sel.should_dim_unit(u1a));
    assert!(!sel.should_dim_net("NET_RECT_OUT"));
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "distinct geometric/domain test variables with conventional short names"
)]
fn moving_unrelated_unit_onto_cached_wire_invalidates_and_reroutes_collided_net() {
    let mut lib = SymbolLibrary::new();
    lib.insert(make_box_symbol("Test:Box"));

    let mut circuit = Circuit::new("collision_invalidation_test");
    circuit.nets.push(Net::new("NET_SIG", None));

    let mut pin_a2 = Pin::new("2", "R", PinElectricalType::Passive);
    pin_a2.state = PinState::Connected {
        net: "NET_SIG".to_owned(),
    };
    let unit_a = Unit::new(
        1,
        None,
        None,
        vec![Pin::new("1", "L", PinElectricalType::Passive), pin_a2],
    );
    let unit_a_id = unit_a.id.clone();

    let unit_b = Unit::new(
        1,
        None,
        None,
        vec![
            Pin::new("1", "L", PinElectricalType::Passive),
            Pin::new("2", "R", PinElectricalType::Passive),
        ],
    );
    let unit_b_id = unit_b.id.clone();

    let mut pin_c1 = Pin::new("1", "L", PinElectricalType::Passive);
    pin_c1.state = PinState::Connected {
        net: "NET_SIG".to_owned(),
    };
    let unit_c = Unit::new(
        1,
        None,
        None,
        vec![pin_c1, Pin::new("2", "R", PinElectricalType::Passive)],
    );
    let unit_c_id = unit_c.id.clone();

    circuit.components.push(Component::new(
        "U1",
        "Test:Box",
        "A",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit_a],
    ));
    circuit.components.push(Component::new(
        "U2",
        "Test:Box",
        "MOVER",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit_b],
    ));
    circuit.components.push(Component::new(
        "U3",
        "Test:Box",
        "C",
        None,
        AssemblyBucket::BasicSmd,
        Sourcing::default(),
        vec![unit_c],
    ));

    // Initially U2 is parked far below (y = 38.1), so NET_SIG routes straight along y = 0.
    let mut layout = SheetLayout::default();
    for (id, x, y) in [
        (unit_a_id, 0.0, 0.0),
        (unit_b_id.clone(), 25.4, 38.1),
        (unit_c_id, 50.8, 0.0),
    ] {
        layout.units.insert(
            id,
            UnitPlacement {
                x,
                y,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
    }

    let scene_v1 = SceneCache::build(&circuit, &lib, &layout, 1);
    assert_eq!(scene_v1.routes.nets["NET_SIG"].segments.len(), 1);
    assert_eq!(scene_v1.routes.nets["NET_SIG"].route_version, 1);

    // Move unrelated U2 directly onto y = 0 (colliding with NET_SIG's cached straight wire).
    layout.units.get_mut(&unit_b_id).unwrap().y = 0.0;
    let scene_v2 = SceneCache::rebuild_incremental(&scene_v1, &circuit, &lib, &layout, 2);

    assert_eq!(scene_v2.routes.nets["NET_SIG"].route_version, 2);
    assert!(scene_v2.routes.nets["NET_SIG"].segments.len() >= 3);
    assert_strict_no_overlap_invariants(&scene_v2);
}
