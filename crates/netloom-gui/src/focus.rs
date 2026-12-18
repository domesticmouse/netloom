//! Unified canvas focus targets and resolution for `Cmd+K` jumps, ERC Diagnostics, and Review Pins.

use netloom_core::erc::{ErcDiagnostic, ErcRule};
use netloom_core::model::{Circuit, Component, PinState, ReviewPin, ReviewTarget, Unit};

use crate::camera::Camera;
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

/// Applies `target` to `selection` and smoothly frames `camera` on its world bounds.
///
/// Returns `true` if `target` resolved to at least one placed element in `scene`.
pub fn apply_focus_target(
    circuit: &Circuit,
    scene: &SceneCache,
    selection: &mut SelectionState,
    camera: &mut Camera,
    viewport_w: f64,
    viewport_h: f64,
    target: &FocusTarget,
) -> bool {
    let Some(bounds) = focus_target_bounds(scene, target) else {
        return false;
    };

    match target {
        FocusTarget::Circuit => {
            selection.clear();
            camera.fit_world(bounds, viewport_w, viewport_h);
        }
        FocusTarget::Component(comp_id) => {
            let unit_hits: Vec<(String, String)> = scene
                .units
                .iter()
                .filter(|u| u.component_id == *comp_id)
                .map(|u| (u.unit_id.clone(), u.component_id.clone()))
                .collect();
            if unit_hits.is_empty() {
                return false;
            }
            selection.select_units_marquee(&unit_hits, false);
            camera.focus_rect(bounds, viewport_w, viewport_h);
        }
        FocusTarget::Unit(unit_id) => {
            let Some(&idx) = scene.unit_index.get(unit_id) else {
                return false;
            };
            let comp_id = scene.units[idx].component_id.clone();
            selection.select_unit(unit_id, &comp_id, false);
            camera.focus_rect(bounds, viewport_w, viewport_h);
        }
        FocusTarget::Pin {
            unit_id,
            component_id,
            pin_number,
        } => {
            let Some(&idx) = scene.unit_index.get(unit_id) else {
                return false;
            };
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
            camera.focus_rect(bounds, viewport_w, viewport_h);
        }
        FocusTarget::Block(block_name) => {
            let unit_hits: Vec<(String, String)> = scene
                .units
                .iter()
                .filter(|u| u.block_name.as_deref() == Some(block_name.as_str()))
                .map(|u| (u.unit_id.clone(), u.component_id.clone()))
                .collect();
            if unit_hits.is_empty() {
                // Block exists in Circuit but has no placed units; avoid mutating selection.
                if !circuit.blocks.iter().any(|b| b.name == *block_name) {
                    return false;
                }
                return false;
            }
            selection.select_units_marquee(&unit_hits, false);
            camera.focus_rect(bounds, viewport_w, viewport_h);
        }
        FocusTarget::Net(net_name) => {
            selection.illuminate_net(net_name.clone());
            camera.focus_rect(bounds, viewport_w, viewport_h);
        }
    }

    true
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
