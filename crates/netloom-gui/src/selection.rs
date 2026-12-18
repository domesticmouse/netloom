//! Interactive selection and Net-illumination state for `netloom-gui`.
//!
//! Tracks selected **Component**, **Unit**(s), **Pin**, and illuminated **Net**
//! across both the main schematic canvas and the corner minimap, and provides
//! deterministic state transitions ready for Phase 3 `viewport_state` / `viewport_highlight`.

use std::collections::HashSet;

use netloom_core::model::{Circuit, PinState};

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
}

impl SelectionState {
    /// Clears all active Unit, Component, Pin, and Net-illumination state (`Esc`).
    pub fn clear(&mut self) {
        self.selected_units.clear();
        self.selected_component = None;
        self.selected_pin = None;
        self.illuminated_net = None;
    }

    /// Returns `true` if nothing is selected or illuminated.
    pub fn is_empty(&self) -> bool {
        self.selected_units.is_empty()
            && self.selected_component.is_none()
            && self.selected_pin.is_none()
            && self.illuminated_net.is_none()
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

    /// Returns `true` if a Net is illuminated and `unit` has at least one Pin on that Net.
    pub fn unit_touches_illuminated_net(&self, unit: &UnitScene) -> bool {
        let Some(ref active_net) = self.illuminated_net else {
            return false;
        };
        unit.pins.iter().any(|p| {
            matches!(
                &p.state,
                PinState::Connected { net } if net == active_net
            )
        })
    }

    /// Returns `true` if a Net is currently illuminated and `unit` is unrelated to it
    /// (and not selected), so the renderer should dim it.
    pub fn should_dim_unit(&self, unit: &UnitScene) -> bool {
        self.illuminated_net.is_some()
            && !self.unit_touches_illuminated_net(unit)
            && !self.selected_units.contains(&unit.unit_id)
    }

    /// Returns `true` if a Net is currently illuminated and `net_name` is a different Net.
    pub fn should_dim_net(&self, net_name: &str) -> bool {
        self.illuminated_net
            .as_deref()
            .is_some_and(|active| active != net_name)
    }

    /// Removes any selected Component, Unit, Pin, or illuminated Net that no longer exists in `circuit`.
    pub fn prune_for_circuit(&mut self, circuit: &Circuit) {
        let valid_components: HashSet<&str> =
            circuit.components.iter().map(|c| c.id.as_str()).collect();
        let valid_units: HashSet<&str> = circuit
            .components
            .iter()
            .flat_map(|c| c.units.iter().map(|u| u.id.as_str()))
            .collect();
        let valid_nets: HashSet<&str> = circuit.nets.iter().map(|n| n.name.as_str()).collect();

        self.selected_units
            .retain(|unit_id| valid_units.contains(unit_id.as_str()));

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
    }
}
