//! Interactive selection and Net-illumination state for `netloom-gui`.
//!
//! Tracks selected **Component**, **Unit**(s), **Pin**, and illuminated **Net**
//! across both the main schematic canvas and the corner minimap, and provides
//! deterministic state transitions ready for Phase 3 `viewport_state` / `viewport_highlight`.

use std::collections::HashSet;

use netloom_core::model::{Circuit, PinState};
use netloom_core::protocol::{ResolvedViewportTarget, ViewportTargetKind};

use crate::scene::UnitScene;

/// Identifies a single selected Pin on a Unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinRef {
    /// Owning `Unit::id`.
    pub unit_id: String,
    /// Owning `Component::id`.
    pub component_id: String,
    /// Component reference designator (e.g., `"U1"`).
    pub refdes: String,
    /// Multi-unit display designator (e.g., `"U1A"`).
    pub display_refdes: String,
    /// Pin number string (e.g., `"3"`).
    pub pin_number: String,
    /// Pin name string (e.g., `"+"`), if non-empty.
    pub pin_name: String,
    /// Connected Net name if the Pin is attached to a Net.
    pub net_name: Option<String>,
}

/// Result of hit-testing a world-space click against Pins, routed Nets, and Units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    /// Hit a specific Pin (highest click priority).
    Pin(PinRef),
    /// Hit a routed Net wire segment.
    Net {
        /// Name of the hit Net.
        net_name: String,
    },
    /// Hit a Unit's symbol body / bounding box.
    Unit {
        /// Hit `Unit::id`.
        unit_id: String,
        /// Owning `Component::id`.
        component_id: String,
    },
}

/// Unified selection and Net-illumination state synchronized between canvas and minimap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionState {
    /// Selected `Unit::id`s (supports single selection and Shift/Cmd/marquee multi-selection).
    pub selected_units: HashSet<String>,
    /// Primary selected `Component::id` (populated when selecting a Unit or Pin).
    pub selected_component: Option<String>,
    /// Selected `Pin`, if a Pin was clicked directly.
    pub selected_pin: Option<PinRef>,
    /// Currently illuminated `Net` name across main canvas and minimap.
    pub illuminated_net: Option<String>,
    /// Units illuminated via `viewport_highlight` (resolved from Component and Unit targets).
    pub highlighted_units: HashSet<String>,
    /// Nets illuminated via `viewport_highlight` (canonical Net names).
    pub highlighted_nets: HashSet<String>,
    /// Ordered resolved targets from the most recent `viewport_highlight` call.
    pub highlighted_targets: Vec<ResolvedViewportTarget>,
    /// Explicitly focused Block name (e.g., via `viewport_focus`), used as fallback for `active_block`.
    pub active_block: Option<String>,
}

impl SelectionState {
    /// Clears all active Unit, Component, Pin, Net-illumination, and highlight state (`Esc`).
    pub fn clear(&mut self) {
        self.selected_units.clear();
        self.selected_component = None;
        self.selected_pin = None;
        self.illuminated_net = None;
        self.highlighted_units.clear();
        self.highlighted_nets.clear();
        self.highlighted_targets.clear();
        self.active_block = None;
    }

    /// Returns `true` if nothing is selected, illuminated, or highlighted.
    pub fn is_empty(&self) -> bool {
        self.selected_units.is_empty()
            && self.selected_component.is_none()
            && self.selected_pin.is_none()
            && self.illuminated_net.is_none()
            && self.highlighted_units.is_empty()
            && self.highlighted_nets.is_empty()
            && self.highlighted_targets.is_empty()
    }

    /// Replaces the active `viewport_highlight` targets across canvas and corner minimap.
    pub fn set_highlights(&mut self, circuit: &Circuit, targets: Vec<ResolvedViewportTarget>) {
        self.highlighted_units.clear();
        self.highlighted_nets.clear();
        for target in &targets {
            match target.kind {
                ViewportTargetKind::Component => {
                    if let Some(comp) = circuit.components.iter().find(|c| c.id == target.id) {
                        for unit in &comp.units {
                            self.highlighted_units.insert(unit.id.clone());
                        }
                    }
                }
                ViewportTargetKind::Unit => {
                    self.highlighted_units.insert(target.id.clone());
                }
                ViewportTargetKind::Net => {
                    self.highlighted_nets.insert(target.label.clone());
                }
                ViewportTargetKind::Block => {}
            }
        }
        self.highlighted_targets = targets;
    }

    /// Clears all active `viewport_highlight` targets and Net illumination while preserving
    /// any interactive Component/Unit/Pin selection.
    pub fn clear_highlights(&mut self) {
        self.highlighted_units.clear();
        self.highlighted_nets.clear();
        self.highlighted_targets.clear();
        self.illuminated_net = None;
    }

    /// Returns `true` when either a click-illuminated Net or any `viewport_highlight` target is active.
    pub fn has_any_illumination(&self) -> bool {
        self.illuminated_net.is_some()
            || !self.highlighted_units.is_empty()
            || !self.highlighted_nets.is_empty()
    }

    /// Returns `true` if `net_name` is illuminated via click-to-illuminate or `viewport_highlight`.
    pub fn is_net_illuminated(&self, net_name: &str) -> bool {
        self.illuminated_net.as_deref() == Some(net_name)
            || self.highlighted_nets.contains(net_name)
    }

    /// Returns `true` if `unit_id` is directly highlighted via `viewport_highlight`.
    pub fn is_unit_highlighted(&self, unit_id: &str) -> bool {
        self.highlighted_units.contains(unit_id)
    }

    /// Selects a Unit (and its owning Component).
    ///
    /// When `additive` is `true` (Shift/Cmd-click), toggles the Unit in `selected_units`
    /// for grouped dragging/rotation.
    pub fn select_unit(&mut self, unit_id: &str, component_id: &str, additive: bool) {
        self.selected_pin = None;
        if additive {
            if self.selected_units.contains(unit_id) {
                self.selected_units.remove(unit_id);
                if self.selected_units.is_empty() {
                    self.selected_component = None;
                }
            } else {
                self.selected_units.insert(unit_id.to_owned());
                self.selected_component = Some(component_id.to_owned());
            }
        } else {
            self.illuminated_net = None;
            if !self.selected_units.contains(unit_id) || self.selected_units.len() > 1 {
                self.selected_units.clear();
                self.selected_units.insert(unit_id.to_owned());
            }
            self.selected_component = Some(component_id.to_owned());
        }
    }

    /// Applies a marquee box selection of `(unit_id, component_id)` pairs.
    pub fn select_units_marquee(&mut self, hits: &[(String, String)], additive: bool) {
        self.selected_pin = None;
        if !additive {
            self.selected_units.clear();
            self.illuminated_net = None;
        }
        for (unit_id, component_id) in hits {
            self.selected_units.insert(unit_id.clone());
            self.selected_component = Some(component_id.clone());
        }
        if self.selected_units.is_empty() {
            self.selected_component = None;
        }
    }

    /// Selects a specific Pin, its owning Unit and Component, and illuminates its connected Net
    /// (if the Pin is attached to a Net).
    pub fn select_pin(&mut self, pin: PinRef) {
        self.selected_units.clear();
        self.selected_units.insert(pin.unit_id.clone());
        self.selected_component = Some(pin.component_id.clone());
        self.illuminated_net.clone_from(&pin.net_name);
        self.selected_pin = Some(pin);
    }

    /// Illuminates a Net across both the main canvas and minimap, clearing Unit/Pin selection.
    pub fn illuminate_net(&mut self, net_name: impl Into<String>) {
        self.selected_units.clear();
        self.selected_component = None;
        self.selected_pin = None;
        self.illuminated_net = Some(net_name.into());
    }

    /// Applies a hit-test click result to this selection state.
    pub fn apply_click(&mut self, target: Option<HitTarget>, additive: bool) {
        match target {
            Some(HitTarget::Pin(pin)) => self.select_pin(pin),
            Some(HitTarget::Net { net_name }) => self.illuminate_net(net_name),
            Some(HitTarget::Unit {
                unit_id,
                component_id,
            }) => self.select_unit(&unit_id, &component_id, additive),
            None => {
                if !additive {
                    self.clear();
                }
            }
        }
    }

    /// Returns `true` if a Net is illuminated (clicked or highlighted) and `unit` has at least one Pin on it.
    pub fn unit_touches_illuminated_net(&self, unit: &UnitScene) -> bool {
        if self.illuminated_net.is_none() && self.highlighted_nets.is_empty() {
            return false;
        }
        unit.pins.iter().any(|p| {
            matches!(
                &p.state,
                PinState::Connected { net } if self.is_net_illuminated(net)
            )
        })
    }

    /// Returns `true` if any illumination/highlight is active and `unit` is unrelated to it
    /// (and not selected or directly highlighted), so the renderer should dim it.
    pub fn should_dim_unit(&self, unit: &UnitScene) -> bool {
        self.has_any_illumination()
            && !self.is_unit_highlighted(&unit.unit_id)
            && !self.unit_touches_illuminated_net(unit)
            && !self.selected_units.contains(&unit.unit_id)
    }

    /// Returns `true` if any illumination/highlight is active and `net_name` is not illuminated.
    pub fn should_dim_net(&self, net_name: &str) -> bool {
        self.has_any_illumination() && !self.is_net_illuminated(net_name)
    }

    /// Removes any selected/highlighted Component, Unit, Pin, Block, or illuminated Net that no longer exists in `circuit`.
    pub fn prune_for_circuit(&mut self, circuit: &Circuit) {
        let valid_components: HashSet<&str> =
            circuit.components.iter().map(|c| c.id.as_str()).collect();
        let valid_units: HashSet<&str> = circuit
            .components
            .iter()
            .flat_map(|c| c.units.iter().map(|u| u.id.as_str()))
            .collect();
        let valid_nets: HashSet<&str> = circuit.nets.iter().map(|n| n.name.as_str()).collect();
        let valid_net_ids: HashSet<&str> = circuit.nets.iter().map(|n| n.id.as_str()).collect();
        let valid_blocks: HashSet<&str> = circuit.blocks.iter().map(|b| b.name.as_str()).collect();

        self.selected_units
            .retain(|unit_id| valid_units.contains(unit_id.as_str()));
        self.highlighted_units
            .retain(|unit_id| valid_units.contains(unit_id.as_str()));
        self.highlighted_nets
            .retain(|net_name| valid_nets.contains(net_name.as_str()));
        self.highlighted_targets.retain(|t| match t.kind {
            ViewportTargetKind::Component => valid_components.contains(t.id.as_str()),
            ViewportTargetKind::Unit => valid_units.contains(t.id.as_str()),
            ViewportTargetKind::Net => valid_net_ids.contains(t.id.as_str()),
            ViewportTargetKind::Block => valid_blocks.contains(t.label.as_str()),
        });

        if self
            .selected_component
            .as_deref()
            .is_some_and(|id| !valid_components.contains(id))
        {
            self.selected_component = None;
        }

        if self.selected_pin.as_ref().is_some_and(|pin| {
            !valid_units.contains(pin.unit_id.as_str())
                || !valid_components.contains(pin.component_id.as_str())
        }) {
            self.selected_pin = None;
        }

        if self
            .illuminated_net
            .as_deref()
            .is_some_and(|net| !valid_nets.contains(net))
        {
            self.illuminated_net = None;
        }

        if self
            .active_block
            .as_deref()
            .is_some_and(|blk| !valid_blocks.contains(blk))
        {
            self.active_block = None;
        }
    }
}
