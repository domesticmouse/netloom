//! Interactive selection and Net-illumination state for `netloom-gui`.
//!
//! Tracks selected **Component**, **Unit**(s), **Pin**, and illuminated **Net**
//! across both the main schematic canvas and the corner minimap, and provides
//! deterministic state transitions ready for Phase 3 `viewport_state` / `viewport_highlight`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use netloom_core::model::{Circuit, PinState};
use netloom_core::protocol::{ResolvedViewportTarget, ViewportTargetKind};

use crate::focus::format_unit_display_refdes;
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
    /// Selected `Unit::id` -> owning `Component::id` (supports single selection and
    /// Shift/Cmd/marquee multi-selection; single source of truth for `selected_component()`).
    selected_units: BTreeMap<String, String>,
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
            && self.selected_pin.is_none()
            && self.illuminated_net.is_none()
            && self.highlighted_units.is_empty()
            && self.highlighted_nets.is_empty()
            && self.highlighted_targets.is_empty()
    }

    /// Returns the unambiguous selected `Component::id` if and only if at least one Unit is
    /// selected and every selected Unit belongs to the same Component.
    pub fn selected_component(&self) -> Option<&str> {
        let mut iter = self.selected_units.values();
        let first = iter.next()?;
        if iter.all(|cid| cid == first) {
            Some(first.as_str())
        } else {
            None
        }
    }

    /// Returns all distinct `Component::id`s owning currently selected Units.
    pub fn selected_component_ids(&self) -> BTreeSet<&str> {
        self.selected_units.values().map(String::as_str).collect()
    }

    /// Returns `true` if `unit_id` is currently selected.
    pub fn is_unit_selected(&self, unit_id: &str) -> bool {
        self.selected_units.contains_key(unit_id)
    }

    /// Iterates over all currently selected `Unit::id`s in deterministic order.
    pub fn selected_unit_ids(&self) -> impl Iterator<Item = &str> {
        self.selected_units.keys().map(String::as_str)
    }

    /// Number of currently selected Units.
    pub fn selected_unit_count(&self) -> usize {
        self.selected_units.len()
    }

    /// Returns `true` if at least one Unit is currently selected.
    pub fn has_selected_units(&self) -> bool {
        !self.selected_units.is_empty()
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

    /// Selects a Unit (and records its owning Component).
    ///
    /// When `additive` is `true` (Shift/Cmd-click), toggles the Unit in `selected_units`
    /// for grouped dragging/rotation.
    pub fn select_unit(&mut self, unit_id: &str, component_id: &str, additive: bool) {
        self.selected_pin = None;
        if additive {
            if self.selected_units.contains_key(unit_id) {
                self.selected_units.remove(unit_id);
            } else {
                self.selected_units
                    .insert(unit_id.to_owned(), component_id.to_owned());
            }
        } else {
            self.illuminated_net = None;
            if !self.selected_units.contains_key(unit_id) || self.selected_units.len() > 1 {
                self.selected_units.clear();
                self.selected_units
                    .insert(unit_id.to_owned(), component_id.to_owned());
            } else {
                self.selected_units
                    .insert(unit_id.to_owned(), component_id.to_owned());
            }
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
            self.selected_units
                .insert(unit_id.clone(), component_id.clone());
        }
    }

    /// Selects a specific Pin, its owning Unit (so `selected_component()` resolves to its
    /// owning Component), and illuminates its connected Net (if attached).
    pub fn select_pin(&mut self, pin: PinRef) {
        self.selected_units.clear();
        self.selected_units
            .insert(pin.unit_id.clone(), pin.component_id.clone());
        self.illuminated_net.clone_from(&pin.net_name);
        self.selected_pin = Some(pin);
    }

    /// Illuminates a Net across both the main canvas and minimap, clearing Unit/Pin selection.
    pub fn illuminate_net(&mut self, net_name: impl Into<String>) {
        self.selected_units.clear();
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
            && !self.selected_units.contains_key(&unit.unit_id)
    }

    /// Returns `true` if any illumination/highlight is active and `net_name` is not illuminated.
    pub fn should_dim_net(&self, net_name: &str) -> bool {
        self.has_any_illumination() && !self.is_net_illuminated(net_name)
    }

    /// Removes any selected/highlighted Component, Unit, Pin, Block, or illuminated Net that no
    /// longer exists in `circuit`, and refreshes cached `PinRef` metadata in place.
    pub fn prune_for_circuit(&mut self, circuit: &Circuit) {
        let valid_components: HashSet<&str> =
            circuit.components.iter().map(|c| c.id.as_str()).collect();
        let unit_to_component: HashMap<&str, &str> = circuit
            .components
            .iter()
            .flat_map(|c| c.units.iter().map(move |u| (u.id.as_str(), c.id.as_str())))
            .collect();
        let valid_nets: HashSet<&str> = circuit.nets.iter().map(|n| n.name.as_str()).collect();
        let valid_net_ids: HashSet<&str> = circuit.nets.iter().map(|n| n.id.as_str()).collect();
        let valid_blocks: HashSet<&str> = circuit.blocks.iter().map(|b| b.name.as_str()).collect();

        self.selected_units.retain(|unit_id, comp_id| {
            if let Some(&actual_comp_id) = unit_to_component.get(unit_id.as_str()) {
                if comp_id.as_str() != actual_comp_id {
                    actual_comp_id.clone_into(comp_id);
                }
                true
            } else {
                false
            }
        });
        self.highlighted_units
            .retain(|unit_id| unit_to_component.contains_key(unit_id.as_str()));
        self.highlighted_nets
            .retain(|net_name| valid_nets.contains(net_name.as_str()));
        self.highlighted_targets.retain(|t| match t.kind {
            ViewportTargetKind::Component => valid_components.contains(t.id.as_str()),
            ViewportTargetKind::Unit => unit_to_component.contains_key(t.id.as_str()),
            ViewportTargetKind::Net => valid_net_ids.contains(t.id.as_str()),
            ViewportTargetKind::Block => valid_blocks.contains(t.label.as_str()),
        });

        if let Some(pin_ref) = &mut self.selected_pin {
            let refreshed = circuit
                .components
                .iter()
                .find(|c| c.id == pin_ref.component_id)
                .and_then(|comp| {
                    let unit = comp.units.iter().find(|u| u.id == pin_ref.unit_id)?;
                    let pin = unit.pins.iter().find(|p| p.number == pin_ref.pin_number)?;
                    Some((comp, unit, pin))
                });
            if let Some((comp, unit, pin)) = refreshed {
                pin_ref.refdes.clone_from(&comp.refdes);
                pin_ref.display_refdes = format_unit_display_refdes(comp, unit);
                pin_ref.pin_name.clone_from(&pin.name);
                pin_ref.net_name = match &pin.state {
                    PinState::Connected { net } => Some(net.clone()),
                    PinState::Floating | PinState::NoConnect => None,
                };
            } else {
                self.selected_pin = None;
            }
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

#[cfg(test)]
mod tests {
    use netloom_core::model::{
        AssemblyBucket, Block, Component, Net, Pin, PinElectricalType, Sourcing, Unit,
    };

    use super::*;

    fn sample_pin(unit_id: &str, component_id: &str) -> PinRef {
        PinRef {
            unit_id: unit_id.into(),
            component_id: component_id.into(),
            refdes: "U1".into(),
            display_refdes: "U1".into(),
            pin_number: "1".into(),
            pin_name: "IN".into(),
            net_name: Some("VCC".into()),
        }
    }

    fn sample_circuit() -> Circuit {
        let mut circuit = Circuit::new("sel_test");
        circuit.blocks.push(Block::new("B1", None, None));

        let mut u1 = Unit::new(
            1,
            None,
            Some("B1"),
            vec![Pin {
                number: "1".into(),
                name: "IN".into(),
                electrical_type: PinElectricalType::Input,
                state: PinState::Connected { net: "VCC".into() },
            }],
        );
        u1.id = "unt_1".into();
        circuit.components.push(Component {
            id: "cmp_1".into(),
            refdes: "U1".into(),
            symbol_id: "Lib:Op".into(),
            value: "TL072".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u1],
        });

        let mut u2 = Unit::new(1, None, Some("B1"), vec![]);
        u2.id = "unt_2".into();
        circuit.components.push(Component {
            id: "cmp_2".into(),
            refdes: "R1".into(),
            symbol_id: "Lib:R".into(),
            value: "10k".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u2],
        });

        let mut net = Net::new("VCC", None);
        net.id = "net_1".into();
        circuit.nets.push(net);
        circuit
    }

    #[test]
    fn is_empty_checks_every_field_independently() {
        assert!(SelectionState::default().is_empty());

        let mut s = SelectionState::default();
        s.select_unit("unt_1", "cmp_1", false);
        assert!(!s.is_empty());

        let s = SelectionState {
            selected_pin: Some(sample_pin("unt_1", "cmp_1")),
            ..Default::default()
        };
        assert!(!s.is_empty());

        let s = SelectionState {
            illuminated_net: Some("VCC".into()),
            ..Default::default()
        };
        assert!(!s.is_empty());

        let mut s = SelectionState::default();
        s.highlighted_units.insert("unt_1".into());
        assert!(!s.is_empty());

        let mut s = SelectionState::default();
        s.highlighted_nets.insert("VCC".into());
        assert!(!s.is_empty());

        let s = SelectionState {
            highlighted_targets: vec![ResolvedViewportTarget {
                kind: ViewportTargetKind::Block,
                id: "blk_1".into(),
                label: "B1".into(),
            }],
            ..Default::default()
        };
        assert!(!s.is_empty());
    }

    #[test]
    fn set_highlights_has_any_illumination_select_and_click_cover_all_guards() {
        let circuit = sample_circuit();

        // set_highlights for Component matches only target.id
        let mut s = SelectionState::default();
        s.set_highlights(
            &circuit,
            vec![ResolvedViewportTarget {
                kind: ViewportTargetKind::Component,
                id: "cmp_2".into(),
                label: "R1".into(),
            }],
        );
        assert!(s.highlighted_units.contains("unt_2"));
        assert!(!s.highlighted_units.contains("unt_1"));

        // has_any_illumination true when only highlighted_nets or only illuminated_net is set
        let mut s_net_hl = SelectionState::default();
        s_net_hl.highlighted_nets.insert("VCC".into());
        assert!(s_net_hl.has_any_illumination());
        let s_net_click = SelectionState {
            illuminated_net: Some("VCC".into()),
            ..Default::default()
        };
        assert!(s_net_click.has_any_illumination());

        // select_unit multi-component returns selected_component == None; additive deselect
        // back to one component restores selected_component to the remaining component.
        let mut s_sel = SelectionState::default();
        s_sel.select_unit("unt_1", "cmp_1", false);
        assert_eq!(s_sel.selected_component(), Some("cmp_1"));
        s_sel.select_unit("unt_2", "cmp_2", true);
        assert_eq!(s_sel.selected_unit_count(), 2);
        assert_eq!(s_sel.selected_component(), None);
        assert_eq!(
            s_sel.selected_component_ids(),
            BTreeSet::from(["cmp_1", "cmp_2"])
        );
        // Additive-deselecting cmp_2 restores cmp_1 deterministically.
        s_sel.select_unit("unt_2", "cmp_2", true);
        assert_eq!(s_sel.selected_unit_count(), 1);
        assert_eq!(s_sel.selected_component(), Some("cmp_1"));

        // Multi-unit single-component selection keeps selected_component == Some(c).
        s_sel.select_unit("unt_1b", "cmp_1", true);
        assert_eq!(s_sel.selected_unit_count(), 2);
        assert_eq!(s_sel.selected_component(), Some("cmp_1"));

        // select_unit non-additive collapses multi-unit selection down to 1
        s_sel.select_unit("unt_1", "cmp_1", false);
        assert_eq!(s_sel.selected_unit_count(), 1);
        assert!(s_sel.is_unit_selected("unt_1"));

        // select_unit non-additive replaces an existing single-unit selection
        s_sel.select_unit("unt_1b", "cmp_1", false);
        assert_eq!(s_sel.selected_unit_count(), 1);
        assert!(!s_sel.is_unit_selected("unt_1"));
        assert!(s_sel.is_unit_selected("unt_1b"));

        // select_units_marquee non-additive replaces vs additive appends
        s_sel.select_units_marquee(&[("unt_2".into(), "cmp_2".into())], false);
        assert_eq!(s_sel.selected_unit_count(), 1);
        assert!(s_sel.is_unit_selected("unt_2"));
        assert_eq!(s_sel.selected_component(), Some("cmp_2"));
        s_sel.select_units_marquee(&[("unt_1".into(), "cmp_1".into())], true);
        assert_eq!(s_sel.selected_unit_count(), 2);
        assert_eq!(s_sel.selected_component(), None);

        // apply_click(None, true) keeps selection; apply_click(None, false) clears
        s_sel.apply_click(None, true);
        assert_eq!(s_sel.selected_unit_count(), 2);
        s_sel.apply_click(None, false);
        assert!(s_sel.is_empty());
    }

    #[test]
    fn prune_for_circuit_retains_valid_clears_stale_and_refreshes_pin_metadata() {
        let mut circuit = sample_circuit();

        // Valid entries are retained
        let mut valid = SelectionState::default();
        valid.select_pin(sample_pin("unt_1", "cmp_1"));
        valid.active_block = Some("B1".into());
        valid.prune_for_circuit(&circuit);
        assert_eq!(valid.selected_component(), Some("cmp_1"));
        assert!(valid.selected_pin.is_some());
        assert_eq!(valid.illuminated_net.as_deref(), Some("VCC"));
        assert_eq!(valid.active_block.as_deref(), Some("B1"));
        assert!(valid.is_unit_selected("unt_1"));

        // Mutating refdes, pin name, and connected net refreshes PinRef in place
        circuit.components[0].refdes = "U9".into();
        circuit.components[0].units[0].pins[0].name = "IN_NEW".into();
        circuit.components[0].units[0].pins[0].state = PinState::Connected { net: "GND".into() };
        valid.prune_for_circuit(&circuit);
        let refreshed_pin = valid.selected_pin.as_ref().expect("pin still exists");
        assert_eq!(refreshed_pin.refdes, "U9");
        assert_eq!(refreshed_pin.display_refdes, "U9");
        assert_eq!(refreshed_pin.pin_name, "IN_NEW");
        assert_eq!(refreshed_pin.net_name.as_deref(), Some("GND"));

        // Removing the pin number clears selected_pin even though unit/component exist
        circuit.components[0].units[0].pins.clear();
        valid.prune_for_circuit(&circuit);
        assert!(valid.selected_pin.is_none());
        assert!(valid.is_unit_selected("unt_1"));

        // Stale component, net, block, and pin (stale unit_id only) are cleared
        let mut stale_unit_pin = SelectionState {
            selected_pin: Some(sample_pin("unt_gone", "cmp_1")),
            illuminated_net: Some("NET_GONE".into()),
            active_block: Some("BLK_GONE".into()),
            ..Default::default()
        };
        stale_unit_pin
            .selected_units
            .insert("unt_gone".into(), "cmp_gone".into());
        stale_unit_pin.prune_for_circuit(&circuit);
        assert_eq!(stale_unit_pin.selected_component(), None);
        assert!(stale_unit_pin.selected_pin.is_none());
        assert!(stale_unit_pin.illuminated_net.is_none());
        assert!(stale_unit_pin.active_block.is_none());
        assert!(!stale_unit_pin.has_selected_units());

        // Stale pin where only component_id is stale (unit_id valid) is also cleared
        let mut stale_comp_pin = SelectionState {
            selected_pin: Some(sample_pin("unt_1", "cmp_gone")),
            ..Default::default()
        };
        stale_comp_pin.prune_for_circuit(&circuit);
        assert!(stale_comp_pin.selected_pin.is_none());

        // Valid unit with a stale cached component_id gets its component_id repaired in place
        let mut stale_comp_unit = SelectionState::default();
        stale_comp_unit.select_unit("unt_1", "cmp_stale", false);
        stale_comp_unit.prune_for_circuit(&circuit);
        assert!(stale_comp_unit.is_unit_selected("unt_1"));
        assert_eq!(stale_comp_unit.selected_component(), Some("cmp_1"));
    }
}
