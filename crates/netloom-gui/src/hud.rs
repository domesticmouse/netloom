//! Floating Part Details HUD data projection.
//!
//! Projects the currently selected Component, Unit, or Pin from the layout-free `Circuit`
//! into a deterministic, UI-ready view model covering refdes, value, footprint, Block(s),
//! Assembly Bucket, connected Pins/Nets, and full multi-vendor sourcing (`lcsc`, `vendor`,
//! `vendor_sku`, `product_url`, local `datasheet_path`, `datasheet_url`, and `notes`).

use std::collections::BTreeSet;

use netloom_core::model::{AssemblyBucket, Circuit, PinElectricalType, PinState};

use crate::focus::format_unit_display_refdes;
use crate::selection::SelectionState;

/// Returns a human-readable label for an [`AssemblyBucket`].
pub const fn assembly_bucket_label(bucket: AssemblyBucket) -> &'static str {
    match bucket {
        AssemblyBucket::BasicSmd => "Basic SMD",
        AssemblyBucket::ExtendedSmd => "Extended SMD",
        AssemblyBucket::ManualTht => "Manual THT",
        AssemblyBucket::Dnp => "DNP",
    }
}

/// Summary of one Unit belonging to the inspected Component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSummaryRow {
    /// Stable `Unit::id`.
    pub unit_id: String,
    /// Display designator (e.g., `"U1A"`, `"U1E"`, or `"R1"`).
    pub display_refdes: String,
    /// 1-based KiCad unit number.
    pub unit_number: u32,
    /// Owning Block name, if assigned.
    pub block: Option<String>,
    /// Number of Pins owned by this Unit.
    pub pin_count: usize,
    /// Whether this Unit is currently focused/selected.
    pub is_selected: bool,
}

/// One Pin row displayed in the Part Details HUD connected Pins/Nets section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinConnectionRow {
    /// Owning `Unit::id`.
    pub unit_id: String,
    /// Unit display designator (e.g., `"U1A"` or `"R1"`).
    pub display_refdes: String,
    /// Pin number string (e.g., `"3"`).
    pub pin_number: String,
    /// Pin name string (e.g., `"+"`, `"OUT"`, or `""`).
    pub pin_name: String,
    /// KiCad electrical type.
    pub electrical_type: PinElectricalType,
    /// Current connection state (Connected to Net, Floating, or No-Connect).
    pub state: PinState,
    /// `true` if this exact Pin is the active selection.
    pub is_selected: bool,
}

/// Multi-vendor sourcing projection for the Part Details HUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcingProjection {
    /// Optional LCSC part number (e.g., `"C2878713"`).
    pub lcsc: Option<String>,
    /// Optional manufacturer part number.
    pub mpn: Option<String>,
    /// Optional manufacturer name.
    pub manufacturer: Option<String>,
    /// Optional vendor name (e.g., `"LCSC"`, `"Tayda"`, `"Thonk"`, `"Mouser"`).
    pub vendor: Option<String>,
    /// Optional vendor-specific SKU.
    pub vendor_sku: Option<String>,
    /// Optional clickable product page URL.
    pub product_url: Option<String>,
    /// Optional upstream datasheet URL.
    pub datasheet_url: Option<String>,
    /// Optional workspace-relative local datasheet path (e.g., `"datasheets/C2878713.pdf"`).
    pub datasheet_path: Option<String>,
    /// Optional engineering or pinout notes.
    pub notes: Option<String>,
}

impl SourcingProjection {
    /// Returns `true` if every sourcing field is empty.
    pub const fn is_empty(&self) -> bool {
        self.lcsc.is_none()
            && self.mpn.is_none()
            && self.manufacturer.is_none()
            && self.vendor.is_none()
            && self.vendor_sku.is_none()
            && self.product_url.is_none()
            && self.datasheet_url.is_none()
            && self.datasheet_path.is_none()
            && self.notes.is_none()
    }
}

/// Complete, UI-ready projection for the occluded floating Part Details HUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartDetailsProjection {
    /// Stable `Component::id`.
    pub component_id: String,
    /// Component reference designator (e.g., `"U1"`, `"R1"`).
    pub refdes: String,
    /// Active display designator (e.g., `"U1A"` when a single Unit is selected, else `"U1"`).
    pub display_refdes: String,
    /// KiCad Symbol Definition ID (e.g., `"Amplifier_Operational:TL074"`).
    pub symbol_id: String,
    /// Component value (e.g., `"TL074HIDR"`, `"100k"`).
    pub value: String,
    /// Optional KiCad footprint ID.
    pub footprint: Option<String>,
    /// Fabrication Assembly Bucket.
    pub assembly_bucket: AssemblyBucket,
    /// Human-readable Assembly Bucket label.
    pub assembly_bucket_label: &'static str,
    /// Selected `Unit::id`, if a single Unit of this Component is focused.
    pub selected_unit_id: Option<String>,
    /// Selected Pin number, if a specific Pin is selected.
    pub selected_pin_number: Option<String>,
    /// Primary Block name for the selected Unit (or first Unit's Block if Component-level).
    pub primary_block: Option<String>,
    /// All distinct Block names referenced by the Component's Units (deterministically sorted).
    pub blocks: Vec<String>,
    /// Summary rows for all Units of this Component.
    pub units: Vec<UnitSummaryRow>,
    /// Pin/Net connection rows (scoped to the selected Unit when one Unit is selected,
    /// or all Units when viewing the full Component).
    pub pins: Vec<PinConnectionRow>,
    /// Full multi-vendor sourcing projection.
    pub sourcing: SourcingProjection,
}

impl PartDetailsProjection {
    /// Projects the current [`SelectionState`] onto a [`PartDetailsProjection`], if a Component,
    /// Unit, or Pin is selected.
    pub fn from_selection(circuit: &Circuit, selection: &SelectionState) -> Option<Self> {
        let component_id = selection.selected_component()?;
        let selected_unit_id = if let Some(pin) = &selection.selected_pin {
            Some(pin.unit_id.as_str())
        } else if selection.selected_unit_count() == 1 {
            selection.selected_unit_ids().next()
        } else {
            None
        };
        let selected_pin_number = selection
            .selected_pin
            .as_ref()
            .map(|p| p.pin_number.as_str());

        Self::for_component(circuit, component_id, selected_unit_id, selected_pin_number)
    }

    /// Projects a specific Component (addressed by `Component::id` or `refdes`) into a
    /// [`PartDetailsProjection`].
    pub fn for_component(
        circuit: &Circuit,
        component_id_or_refdes: &str,
        selected_unit_id: Option<&str>,
        selected_pin_number: Option<&str>,
    ) -> Option<Self> {
        let comp = circuit
            .components
            .iter()
            .find(|c| c.id == component_id_or_refdes || c.refdes == component_id_or_refdes)?;

        let active_unit = selected_unit_id.and_then(|uid| comp.units.iter().find(|u| u.id == uid));

        let display_refdes = active_unit.map_or_else(
            || comp.refdes.clone(),
            |u| format_unit_display_refdes(comp, u),
        );

        let mut block_set = BTreeSet::new();
        let mut units = Vec::with_capacity(comp.units.len());
        for unit in &comp.units {
            if let Some(block) = unit.block.as_deref().filter(|b| !b.trim().is_empty()) {
                block_set.insert(block.to_owned());
            }
            units.push(UnitSummaryRow {
                unit_id: unit.id.clone(),
                display_refdes: format_unit_display_refdes(comp, unit),
                unit_number: unit.unit_number,
                block: unit.block.clone(),
                pin_count: unit.pins.len(),
                is_selected: active_unit.is_some_and(|u| u.id == unit.id),
            });
        }

        let primary_block = active_unit
            .and_then(|u| u.block.clone())
            .or_else(|| comp.units.iter().find_map(|u| u.block.clone()));

        let pin_units: Vec<_> = if let Some(u) = active_unit {
            vec![u]
        } else {
            comp.units.iter().collect()
        };

        let mut pins = Vec::new();
        for unit in pin_units {
            let unit_ref = format_unit_display_refdes(comp, unit);
            for pin in &unit.pins {
                let is_selected = selected_pin_number.is_some_and(|num| {
                    num == pin.number
                        && active_unit.is_none_or(|selected_u| selected_u.id == unit.id)
                });
                pins.push(PinConnectionRow {
                    unit_id: unit.id.clone(),
                    display_refdes: unit_ref.clone(),
                    pin_number: pin.number.clone(),
                    pin_name: pin.name.clone(),
                    electrical_type: pin.electrical_type,
                    state: pin.state.clone(),
                    is_selected,
                });
            }
        }

        let sourcing = SourcingProjection {
            lcsc: comp.sourcing.lcsc.clone(),
            mpn: comp.sourcing.mpn.clone(),
            manufacturer: comp.sourcing.manufacturer.clone(),
            vendor: comp.sourcing.vendor.clone(),
            vendor_sku: comp.sourcing.vendor_sku.clone(),
            product_url: comp.sourcing.product_url.clone(),
            datasheet_url: comp.sourcing.datasheet_url.clone(),
            datasheet_path: comp.sourcing.datasheet_path.clone(),
            notes: comp.sourcing.notes.clone(),
        };

        Some(Self {
            component_id: comp.id.clone(),
            refdes: comp.refdes.clone(),
            display_refdes,
            symbol_id: comp.symbol_id.clone(),
            value: comp.value.clone(),
            footprint: comp.footprint.clone(),
            assembly_bucket: comp.assembly_bucket,
            assembly_bucket_label: assembly_bucket_label(comp.assembly_bucket),
            selected_unit_id: active_unit.map(|u| u.id.clone()),
            selected_pin_number: selected_pin_number.map(str::to_owned),
            primary_block,
            blocks: block_set.into_iter().collect(),
            units,
            pins,
            sourcing,
        })
    }
}

/// Summary row for one Component in a multi-component canvas selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentSummaryRow {
    /// Owning `Component::id`.
    pub component_id: String,
    /// Reference designator (e.g., `"R1"`).
    pub refdes: String,
    /// Component value (e.g., `"10k"`).
    pub value: String,
    /// Number of Units of this Component currently selected.
    pub selected_unit_count: usize,
}

/// Read-only HUD summary shown when Units from 2 or more distinct Components are selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiComponentSummary {
    /// Selected Components sorted by `refdes`.
    pub components: Vec<ComponentSummaryRow>,
    /// Total number of selected Units across all listed Components.
    pub total_selected_units: usize,
}

impl MultiComponentSummary {
    /// Projects a multi-component [`SelectionState`] into a [`MultiComponentSummary`], returning
    /// `None` when fewer than 2 distinct Components are selected.
    pub fn from_selection(circuit: &Circuit, selection: &SelectionState) -> Option<Self> {
        let component_ids = selection.selected_component_ids();
        if component_ids.len() < 2 {
            return None;
        }

        let mut components: Vec<ComponentSummaryRow> = circuit
            .components
            .iter()
            .filter(|c| component_ids.contains(c.id.as_str()))
            .filter_map(|c| {
                let selected_unit_count = c
                    .units
                    .iter()
                    .filter(|u| selection.is_unit_selected(&u.id))
                    .count();
                (selected_unit_count > 0).then(|| ComponentSummaryRow {
                    component_id: c.id.clone(),
                    refdes: c.refdes.clone(),
                    value: c.value.clone(),
                    selected_unit_count,
                })
            })
            .collect();

        if components.len() < 2 {
            return None;
        }

        components.sort_by(|a, b| {
            a.refdes
                .cmp(&b.refdes)
                .then_with(|| a.component_id.cmp(&b.component_id))
        });
        let total_selected_units = components.iter().map(|c| c.selected_unit_count).sum();

        Some(Self {
            components,
            total_selected_units,
        })
    }
}

#[cfg(test)]
mod tests {
    use netloom_core::model::{AssemblyBucket, Component, Sourcing, Unit};

    use super::*;

    fn two_component_circuit() -> Circuit {
        let mut circuit = Circuit::new("hud_multi");
        let mut u1a = Unit::new(1, None, None, vec![]);
        u1a.id = "unt_u1a".into();
        let mut u1b = Unit::new(2, None, None, vec![]);
        u1b.id = "unt_u1b".into();
        circuit.components.push(Component {
            id: "cmp_u1".into(),
            refdes: "U1".into(),
            symbol_id: "Lib:Op".into(),
            value: "TL072".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u1a, u1b],
        });

        let mut r1 = Unit::new(1, None, None, vec![]);
        r1.id = "unt_r1".into();
        circuit.components.push(Component {
            id: "cmp_r1".into(),
            refdes: "R1".into(),
            symbol_id: "Lib:R".into(),
            value: "10k".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![r1],
        });
        circuit
    }

    #[test]
    fn multi_component_summary_returns_none_for_single_component_and_some_for_two_plus() {
        let circuit = two_component_circuit();
        let mut sel = SelectionState::default();

        // Single unit -> PartDetailsProjection only
        sel.select_unit("unt_u1a", "cmp_u1", false);
        assert!(PartDetailsProjection::from_selection(&circuit, &sel).is_some());
        assert!(MultiComponentSummary::from_selection(&circuit, &sel).is_none());

        // Multi-unit of same component -> PartDetailsProjection only
        sel.select_unit("unt_u1b", "cmp_u1", true);
        assert!(PartDetailsProjection::from_selection(&circuit, &sel).is_some());
        assert!(MultiComponentSummary::from_selection(&circuit, &sel).is_none());

        // Two distinct components -> MultiComponentSummary sorted by refdes
        sel.select_unit("unt_r1", "cmp_r1", true);
        assert!(PartDetailsProjection::from_selection(&circuit, &sel).is_none());
        let summary =
            MultiComponentSummary::from_selection(&circuit, &sel).expect("multi-component summary");
        assert_eq!(summary.total_selected_units, 3);
        assert_eq!(summary.components.len(), 2);
        assert_eq!(summary.components[0].refdes, "R1");
        assert_eq!(summary.components[0].selected_unit_count, 1);
        assert_eq!(summary.components[1].refdes, "U1");
        assert_eq!(summary.components[1].selected_unit_count, 2);
    }
}
