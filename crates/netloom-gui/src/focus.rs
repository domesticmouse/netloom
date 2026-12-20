//! Unified canvas focus targets and resolution for `Cmd+K` jumps, ERC Diagnostics, and Review Pins.

use netloom_core::erc::{ErcDiagnostic, ErcRule};
use netloom_core::model::{Circuit, Component, PinState, ReviewPin, ReviewTarget, Unit};

use crate::camera::{Camera, CameraError};
use crate::geometry::WorldRect;
use crate::scene::SceneCache;
use crate::selection::{PinRef, SelectionState};

/// Canonical entity target that the schematic viewport can focus and select/illuminate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FocusTarget {
    /// Focus the entire Circuit (fit all placed Units).
    Circuit,
    /// Focus a single Component by `Component::id` (`cmp_...`).
    Component(String),
    /// Focus a single Unit by `Unit::id` (`unt_...`).
    Unit(String),
    /// Focus a specific Pin on a Unit.
    Pin {
        /// Owning `Unit::id`.
        unit_id: String,
        /// Owning `Component::id`.
        component_id: String,
        /// Pin number string (e.g., `"3"`).
        pin_number: String,
    },
    /// Focus all Units assigned to a named Block.
    Block(String),
    /// Focus and illuminate a named Net (or Power Rail).
    Net(String),
}

/// Formats a human-readable display designator for a Component Unit (e.g., `"U1A"` or `"R1"`).
pub fn format_unit_display_refdes(comp: &Component, unit: &Unit) -> String {
    if comp.units.len() <= 1 {
        return comp.refdes.clone();
    }
    if let Some(name) = unit.name.as_deref().filter(|n| !n.trim().is_empty()) {
        format!("{}{}", comp.refdes, name)
    } else {
        format!("{}.{}", comp.refdes, unit.unit_number)
    }
}

/// Resolves an [`ErcDiagnostic`] to a canvas [`FocusTarget`], if its target exists in `circuit`.
pub fn resolve_erc_diagnostic_target(
    circuit: &Circuit,
    diag: &ErcDiagnostic,
) -> Option<FocusTarget> {
    let target = diag.target.trim();
    match diag.rule {
        ErcRule::MissingSmdLcsc | ErcRule::MissingSmdFootprint => {
            find_component(circuit, target).map(|c| FocusTarget::Component(c.id.clone()))
        }
        ErcRule::UndrivenPowerRail => {
            find_net(circuit, target).map(|n| FocusTarget::Net(n.name.clone()))
        }
        ErcRule::PinElectricalConflict => {
            // Canonical format: `<net_name>:<refdes>.<pin>,...` or `<net_name>`.
            let net_part = target.split(':').next().unwrap_or(target).trim();
            if let Some(net) = find_net(circuit, net_part) {
                return Some(FocusTarget::Net(net.name.clone()));
            }
            if let Some(pins_part) = target.split_once(':').map(|(_, rest)| rest)
                && let Some(first_pin) = pins_part.split(',').next()
                && let Some(pin_target) = resolve_pin_address(circuit, first_pin.trim())
            {
                return Some(pin_target);
            }
            None
        }
        ErcRule::FloatingPin => resolve_pin_address(circuit, target),
        ErcRule::UnusedMultiUnit => resolve_unit_address(circuit, target),
    }
}

/// Resolves a persisted [`ReviewPin`] to a canvas [`FocusTarget`].
///
/// Returns `None` for orphaned Review Pins or when the anchored entity is no longer present.
pub fn resolve_review_pin_target(circuit: &Circuit, pin: &ReviewPin) -> Option<FocusTarget> {
    if pin.orphaned {
        return None;
    }
    match &pin.target {
        ReviewTarget::Circuit => Some(FocusTarget::Circuit),
        ReviewTarget::Block { id } => circuit
            .blocks
            .iter()
            .find(|b| b.id == *id || b.name == *id)
            .map(|b| FocusTarget::Block(b.name.clone())),
        ReviewTarget::Component { id } => circuit
            .components
            .iter()
            .find(|c| c.id == *id || c.refdes == *id)
            .map(|c| FocusTarget::Component(c.id.clone())),
        ReviewTarget::Unit { id } => circuit
            .components
            .iter()
            .flat_map(|c| c.units.iter())
            .find(|u| u.id == *id)
            .map(|u| FocusTarget::Unit(u.id.clone())),
        ReviewTarget::Pin {
            component_id,
            pin_number,
        } => {
            let comp = circuit
                .components
                .iter()
                .find(|c| c.id == *component_id || c.refdes == *component_id)?;
            let unit = comp
                .units
                .iter()
                .find(|u| u.pins.iter().any(|p| p.number == *pin_number))?;
            Some(FocusTarget::Pin {
                unit_id: unit.id.clone(),
                component_id: comp.id.clone(),
                pin_number: pin_number.clone(),
            })
        }
        ReviewTarget::Net { id } => circuit
            .nets
            .iter()
            .find(|n| n.id == *id || n.name == *id)
            .map(|n| FocusTarget::Net(n.name.clone())),
    }
}

/// Computes the world-space bounding rectangle covering `target` in `scene`.
pub fn focus_target_bounds(scene: &SceneCache, target: &FocusTarget) -> Option<WorldRect> {
    match target {
        FocusTarget::Circuit => Some(scene.world_bounds),
        FocusTarget::Component(comp_id) => union_rect(
            scene
                .units
                .iter()
                .filter(|u| u.component_id == *comp_id)
                .map(|u| u.bounds),
        ),
        FocusTarget::Unit(unit_id) => scene
            .unit_index
            .get(unit_id)
            .map(|&idx| scene.units[idx].bounds),
        FocusTarget::Pin {
            unit_id,
            pin_number,
            ..
        } => {
            let &idx = scene.unit_index.get(unit_id)?;
            let unit = &scene.units[idx];
            if let Some(pin) = unit.pins.iter().find(|p| p.number == *pin_number) {
                Some(WorldRect::from_corners(pin.connection_point, pin.body_point).padded(6.0))
            } else {
                Some(unit.bounds)
            }
        }
        FocusTarget::Block(block_name) => union_rect(
            scene
                .units
                .iter()
                .filter(|u| u.block_name.as_deref() == Some(block_name.as_str()))
                .map(|u| u.bounds),
        ),
        FocusTarget::Net(net_name) => {
            let mut rects = Vec::new();
            if let Some(routed) = scene.routes.nets.get(net_name) {
                for seg in &routed.segments {
                    rects.push(WorldRect::from_corners(seg.start, seg.end));
                }
                for ep in &routed.endpoints {
                    rects.push(
                        WorldRect::from_corners(ep.connection_point, ep.connection_point)
                            .padded(4.0),
                    );
                }
            }
            for unit in &scene.units {
                for pin in &unit.pins {
                    if matches!(&pin.state, PinState::Connected { net } if net == net_name) {
                        rects.push(
                            WorldRect::from_corners(pin.connection_point, pin.body_point)
                                .padded(4.0),
                        );
                    }
                }
            }
            union_rect(rects)
        }
    }
}

/// Applies `target` to `selection` and frames `camera` on its world bounds.
///
/// Validates and updates `camera` before mutating `selection` so failed camera updates leave
/// `selection` unchanged. Returns `Ok(false)` if `target` has no placed geometry in `scene`,
/// `Ok(true)` if `camera` framed the target and `selection` was updated, or `Err(CameraError)`
/// if the camera update failed.
pub fn apply_focus_target(
    _circuit: &Circuit,
    scene: &SceneCache,
    selection: &mut SelectionState,
    camera: &mut Camera,
    viewport_w: f64,
    viewport_h: f64,
    target: &FocusTarget,
) -> Result<bool, CameraError> {
    let Some(bounds) = focus_target_bounds(scene, target) else {
        return Ok(false);
    };

    match target {
        FocusTarget::Circuit => {
            camera.fit_world(bounds, viewport_w, viewport_h)?;
            selection.clear();
        }
        FocusTarget::Component(comp_id) => {
            let unit_hits: Vec<(String, String)> = scene
                .units
                .iter()
                .filter(|u| u.component_id == *comp_id)
                .map(|u| (u.unit_id.clone(), u.component_id.clone()))
                .collect();
            if unit_hits.is_empty() {
                return Ok(false);
            }
            camera.focus_rect(bounds, viewport_w, viewport_h)?;
            selection.select_units_marquee(&unit_hits, false);
        }
        FocusTarget::Unit(unit_id) => {
            let Some(&idx) = scene.unit_index.get(unit_id) else {
                return Ok(false);
            };
            let comp_id = scene.units[idx].component_id.clone();
            camera.focus_rect(bounds, viewport_w, viewport_h)?;
            selection.select_unit(unit_id, &comp_id, false);
        }
        FocusTarget::Pin {
            unit_id,
            component_id,
            pin_number,
        } => {
            let Some(&idx) = scene.unit_index.get(unit_id) else {
                return Ok(false);
            };
            camera.focus_rect(bounds, viewport_w, viewport_h)?;
            let unit = &scene.units[idx];
            if let Some(pin) = unit.pins.iter().find(|p| p.number == *pin_number) {
                let net_name = match &pin.state {
                    PinState::Connected { net } => Some(net.clone()),
                    PinState::Floating | PinState::NoConnect => None,
                };
                selection.select_pin(PinRef {
                    unit_id: unit.unit_id.clone(),
                    component_id: component_id.clone(),
                    refdes: unit.refdes.clone(),
                    display_refdes: unit.display_refdes.clone(),
                    pin_number: pin.number.clone(),
                    pin_name: pin.name.clone(),
                    net_name,
                });
            } else {
                selection.select_unit(unit_id, component_id, false);
            }
        }
        FocusTarget::Block(block_name) => {
            let unit_hits: Vec<(String, String)> = scene
                .units
                .iter()
                .filter(|u| u.block_name.as_deref() == Some(block_name.as_str()))
                .map(|u| (u.unit_id.clone(), u.component_id.clone()))
                .collect();
            if unit_hits.is_empty() {
                // Block has no placed units in the scene; avoid mutating selection.
                return Ok(false);
            }
            camera.focus_rect(bounds, viewport_w, viewport_h)?;
            selection.select_units_marquee(&unit_hits, false);
        }
        FocusTarget::Net(net_name) => {
            camera.focus_rect(bounds, viewport_w, viewport_h)?;
            selection.illuminate_net(net_name.clone());
        }
    }

    Ok(true)
}

fn find_component<'a>(circuit: &'a Circuit, target: &str) -> Option<&'a Component> {
    circuit
        .components
        .iter()
        .find(|c| c.refdes == target || c.id == target)
}

fn find_net<'a>(circuit: &'a Circuit, target: &str) -> Option<&'a netloom_core::model::Net> {
    circuit
        .nets
        .iter()
        .find(|n| n.name == target || n.id == target)
}

fn resolve_pin_address(circuit: &Circuit, address: &str) -> Option<FocusTarget> {
    let (comp_token, pin_number) = address.rsplit_once('.')?;
    let comp = find_component(circuit, comp_token.trim())?;
    let pin_num = pin_number.trim();
    let unit = comp
        .units
        .iter()
        .find(|u| u.pins.iter().any(|p| p.number == pin_num))?;
    Some(FocusTarget::Pin {
        unit_id: unit.id.clone(),
        component_id: comp.id.clone(),
        pin_number: pin_num.to_owned(),
    })
}

fn resolve_unit_address(circuit: &Circuit, address: &str) -> Option<FocusTarget> {
    if let Some(unit) = circuit
        .components
        .iter()
        .flat_map(|c| c.units.iter())
        .find(|u| u.id == address)
    {
        return Some(FocusTarget::Unit(unit.id.clone()));
    }
    let (comp_token, unit_token) = address.rsplit_once('.')?;
    let comp = find_component(circuit, comp_token.trim())?;
    let unit_num: u32 = unit_token.trim().parse().ok()?;
    let unit = comp.units.iter().find(|u| u.unit_number == unit_num)?;
    Some(FocusTarget::Unit(unit.id.clone()))
}

fn union_rect(rects: impl IntoIterator<Item = WorldRect>) -> Option<WorldRect> {
    let mut iter = rects.into_iter();
    let mut acc = iter.next()?;
    for r in iter {
        acc.expand_rect(r);
    }
    Some(acc)
}

#[cfg(test)]
mod tests {
    use netloom_core::erc::{ErcDiagnostic, ErcSeverity};
    use netloom_core::model::{
        AssemblyBucket, Block, Net, Pin, PinElectricalType, SheetLayout, Sourcing, UnitPlacement,
    };
    use netloom_core::symbol::SymbolLibrary;

    use super::*;

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn sample_circuit_and_scene() -> (Circuit, SceneCache) {
        let mut circuit = Circuit::new("focus_test");
        let mut b1 = Block::new("B1", None, None);
        b1.id = "blk_1".into();
        let mut b2 = Block::new("B2", None, None);
        b2.id = "blk_2".into();
        circuit.blocks.push(b1);
        circuit.blocks.push(b2);

        let mut u1_a = Unit::new(
            1,
            Some("A"),
            Some("B1"),
            vec![
                Pin::new("1", "IN", PinElectricalType::Input),
                Pin::new("2", "OUT", PinElectricalType::Output),
            ],
        );
        u1_a.id = "unt_1a".into();
        let mut u1_b = Unit::new(
            2,
            Some("B"),
            Some("B1"),
            vec![Pin::new("3", "AUX", PinElectricalType::Passive)],
        );
        u1_b.id = "unt_1b".into();
        circuit.components.push(Component {
            id: "cmp_1".into(),
            refdes: "U1".into(),
            symbol_id: "Lib:Dual".into(),
            value: "TL072".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u1_a, u1_b],
        });

        let mut u2_a = Unit::new(
            1,
            None,
            Some("B2"),
            vec![Pin::new("1", "P1", PinElectricalType::Passive)],
        );
        u2_a.id = "unt_2a".into();
        circuit.components.push(Component {
            id: "cmp_2".into(),
            refdes: "R1".into(),
            symbol_id: "Lib:R".into(),
            value: "10k".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u2_a],
        });

        let mut n1 = Net::new("VCC", None);
        n1.id = "net_1".into();
        let mut n2 = Net::new("GND", None);
        n2.id = "net_2".into();
        circuit.nets.push(n1);
        circuit.nets.push(n2);

        let mut layout = SheetLayout::default();
        layout.units.insert(
            "unt_1a".into(),
            UnitPlacement {
                x: 0.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
        layout.units.insert(
            "unt_1b".into(),
            UnitPlacement {
                x: 40.0,
                y: 0.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );
        layout.units.insert(
            "unt_2a".into(),
            UnitPlacement {
                x: 200.0,
                y: 200.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );

        let symbols = SymbolLibrary::parse(
            r#"(kicad_symbol_lib (version 20241209) (generator netloom)
                (symbol "Lib:Dual"
                    (symbol "Dual_1_1"
                        (pin input line (at -5.08 2.54 0) (length 2.54)
                            (name "IN" (effects (font (size 1.27 1.27))))
                            (number "1" (effects (font (size 1.27 1.27))))
                        )
                        (pin output line (at 5.08 -2.54 180) (length 2.54)
                            (name "OUT" (effects (font (size 1.27 1.27))))
                            (number "2" (effects (font (size 1.27 1.27))))
                        )
                    )
                )
            )"#,
        )
        .unwrap();
        let scene = SceneCache::build(&circuit, &symbols, &layout, 1);
        (circuit, scene)
    }

    #[test]
    fn resolve_review_pin_target_handles_id_name_and_missing_for_all_variants() {
        let (circuit, _) = sample_circuit_and_scene();
        let mk = |target| ReviewPin::new(target, "a", "m", None);

        // Block by id, by name, missing
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Block { id: "blk_2".into() })),
            Some(FocusTarget::Block("B2".into()))
        );
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Block { id: "B2".into() })),
            Some(FocusTarget::Block("B2".into()))
        );
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Block { id: "NOPE".into() })),
            None
        );

        // Component by id, by refdes, missing
        assert_eq!(
            resolve_review_pin_target(
                &circuit,
                &mk(ReviewTarget::Component { id: "cmp_2".into() })
            ),
            Some(FocusTarget::Component("cmp_2".into()))
        );
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Component { id: "R1".into() })),
            Some(FocusTarget::Component("cmp_2".into()))
        );
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Component { id: "NOPE".into() })),
            None
        );

        // Pin by component id, by refdes, specific pin on second unit, missing
        assert_eq!(
            resolve_review_pin_target(
                &circuit,
                &mk(ReviewTarget::Pin {
                    component_id: "cmp_1".into(),
                    pin_number: "3".into(),
                })
            ),
            Some(FocusTarget::Pin {
                unit_id: "unt_1b".into(),
                component_id: "cmp_1".into(),
                pin_number: "3".into(),
            })
        );
        assert_eq!(
            resolve_review_pin_target(
                &circuit,
                &mk(ReviewTarget::Pin {
                    component_id: "U1".into(),
                    pin_number: "2".into(),
                })
            ),
            Some(FocusTarget::Pin {
                unit_id: "unt_1a".into(),
                component_id: "cmp_1".into(),
                pin_number: "2".into(),
            })
        );
        assert_eq!(
            resolve_review_pin_target(
                &circuit,
                &mk(ReviewTarget::Pin {
                    component_id: "U1".into(),
                    pin_number: "99".into(),
                })
            ),
            None
        );
        assert_eq!(
            resolve_review_pin_target(
                &circuit,
                &mk(ReviewTarget::Pin {
                    component_id: "NOPE".into(),
                    pin_number: "1".into(),
                })
            ),
            None
        );

        // Net by id, by name, missing
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Net { id: "net_2".into() })),
            Some(FocusTarget::Net("GND".into()))
        );
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Net { id: "GND".into() })),
            Some(FocusTarget::Net("GND".into()))
        );
        assert_eq!(
            resolve_review_pin_target(&circuit, &mk(ReviewTarget::Net { id: "NOPE".into() })),
            None
        );
    }

    #[test]
    fn resolve_erc_diagnostic_target_covers_net_pin_and_unit_addresses() {
        let (circuit, _) = sample_circuit_and_scene();
        let diag = |rule, target: &str| ErcDiagnostic {
            rule,
            severity: ErcSeverity::Error,
            target: target.into(),
            message: String::new(),
            waived: false,
            waiver_id: None,
            waiver_rationale: None,
        };

        // UndrivenPowerRail: by net name, by net id, missing
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::UndrivenPowerRail, "GND")),
            Some(FocusTarget::Net("GND".into()))
        );
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::UndrivenPowerRail, "net_2")),
            Some(FocusTarget::Net("GND".into()))
        );
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::UndrivenPowerRail, "NOPE")),
            None
        );

        // FloatingPin: specific pin on unit 2, missing pin
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::FloatingPin, "U1.3")),
            Some(FocusTarget::Pin {
                unit_id: "unt_1b".into(),
                component_id: "cmp_1".into(),
                pin_number: "3".into(),
            })
        );
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::FloatingPin, "U1.99")),
            None
        );

        // UnusedMultiUnit: by unit id, by refdes.unit_number, missing
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::UnusedMultiUnit, "unt_1b")),
            Some(FocusTarget::Unit("unt_1b".into()))
        );
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::UnusedMultiUnit, "U1.2")),
            Some(FocusTarget::Unit("unt_1b".into()))
        );
        assert_eq!(
            resolve_erc_diagnostic_target(&circuit, &diag(ErcRule::UnusedMultiUnit, "U1.9")),
            None
        );
    }

    #[test]
    fn focus_target_bounds_and_apply_focus_target_distinguish_components_pins_and_blocks() {
        let (circuit, scene) = sample_circuit_and_scene();

        // Component bounds pick only the matching component
        let comp1_bounds =
            focus_target_bounds(&scene, &FocusTarget::Component("cmp_1".into())).unwrap();
        let comp2_bounds =
            focus_target_bounds(&scene, &FocusTarget::Component("cmp_2".into())).unwrap();
        assert_ne!(comp1_bounds, comp2_bounds);
        assert!(comp2_bounds.min_x > 100.0);

        // Block bounds pick only the matching block
        let block1_bounds = focus_target_bounds(&scene, &FocusTarget::Block("B1".into())).unwrap();
        let block2_bounds = focus_target_bounds(&scene, &FocusTarget::Block("B2".into())).unwrap();
        assert_ne!(block1_bounds, block2_bounds);
        assert!(block2_bounds.min_x > 100.0);

        // Pin bounds distinguish pins 1 and 2 on the same unit
        let pin1_bounds = focus_target_bounds(
            &scene,
            &FocusTarget::Pin {
                unit_id: "unt_1a".into(),
                component_id: "cmp_1".into(),
                pin_number: "1".into(),
            },
        )
        .unwrap();
        let pin2_bounds = focus_target_bounds(
            &scene,
            &FocusTarget::Pin {
                unit_id: "unt_1a".into(),
                component_id: "cmp_1".into(),
                pin_number: "2".into(),
            },
        )
        .unwrap();
        assert_ne!(pin1_bounds, pin2_bounds);
        // Pin 1 is on the left (-5.08 mm) and Pin 2 is on the right (+5.08 mm), so swapping fails.
        assert!(
            pin1_bounds.min_x < pin2_bounds.min_x,
            "expected pin 1 ({pin1_bounds:?}) left of pin 2 ({pin2_bounds:?})"
        );

        // apply_focus_target on Pin selects exact pin number
        let mut selection = SelectionState::default();
        let mut camera = Camera::default();
        assert_eq!(
            apply_focus_target(
                &circuit,
                &scene,
                &mut selection,
                &mut camera,
                800.0,
                600.0,
                &FocusTarget::Pin {
                    unit_id: "unt_1a".into(),
                    component_id: "cmp_1".into(),
                    pin_number: "2".into(),
                },
            ),
            Ok(true)
        );
        assert_eq!(
            selection
                .selected_pin
                .as_ref()
                .map(|p| p.pin_number.as_str()),
            Some("2")
        );

        // Failed camera focus (collapsed viewport) leaves selection unchanged.
        let prev_camera = camera;
        assert_eq!(
            apply_focus_target(
                &circuit,
                &scene,
                &mut selection,
                &mut camera,
                1.0,
                600.0,
                &FocusTarget::Block("B2".into()),
            ),
            Err(CameraError::ViewportTooSmall)
        );
        assert_eq!(camera, prev_camera);
        assert_eq!(
            selection
                .selected_pin
                .as_ref()
                .map(|p| p.pin_number.as_str()),
            Some("2")
        );

        // apply_focus_target on Block selects only units in that block
        assert_eq!(
            apply_focus_target(
                &circuit,
                &scene,
                &mut selection,
                &mut camera,
                800.0,
                600.0,
                &FocusTarget::Block("B2".into()),
            ),
            Ok(true)
        );
        assert!(selection.is_unit_selected("unt_2a"));
        assert!(!selection.is_unit_selected("unt_1a"));
    }
}
