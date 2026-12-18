//! Inline pin-only custom Symbol Definition materialization into KiCad 10 `.kicad_sym`
//! lockfile entries (ADR-0003).

use std::collections::{BTreeMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::protocol::PinSpec;
use crate::symbol::{
    FillType, PinGraphicStyle, Point, Stroke, SymbolDefinition, SymbolGraphic, SymbolPin,
    SymbolProperty, SymbolUnit,
};

fn default_reference_prefix() -> String {
    "U".to_owned()
}

/// Unit specification for an inline pin-only custom Symbol Definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CustomUnitSpec {
    /// 1-based KiCad unit number.
    pub unit_number: u32,
    /// Pins owned by this unit.
    pub pins: Vec<PinSpec>,
}

/// Inline pin-only custom Symbol Definition that materializes into `<board>.symbols.kicad_sym`
/// as a deterministic KiCad 10 rectangular symbol without requiring an external `.kicad_sym` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CustomSymbolSpec {
    /// Canonical KiCad-style symbol ID (e.g., `"Custom:PJ398SM"`).
    pub symbol_id: String,
    /// Reference designator prefix (defaults to `"U"`).
    #[serde(default = "default_reference_prefix")]
    pub reference_prefix: String,
    /// Optional default Value property (defaults to symbol name after `:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Optional default Footprint property.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<String>,
    /// Optional Datasheet URL or path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet: Option<String>,
    /// Optional human-readable Description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Units and pins to materialize.
    pub units: Vec<CustomUnitSpec>,
}

/// Materializes an inline pin-only `CustomSymbolSpec` into a flattened `SymbolDefinition`
/// with valid KiCad 10 rectangular body geometry and 2.54mm-grid pins.
pub fn materialize_custom_symbol(spec: &CustomSymbolSpec) -> Result<SymbolDefinition, CoreError> {
    if spec.symbol_id.trim().is_empty() {
        return Err(CoreError::Validation(
            "custom symbol_id cannot be empty".into(),
        ));
    }
    if spec.units.is_empty() {
        return Err(CoreError::Validation(format!(
            "custom symbol '{}' must define at least one unit",
            spec.symbol_id
        )));
    }

    let mut seen_units = HashSet::new();
    let mut seen_pins = HashSet::new();
    let mut units = BTreeMap::new();

    for unit_spec in &spec.units {
        let unit = build_custom_unit(&spec.symbol_id, unit_spec, &mut seen_units, &mut seen_pins)?;
        units.insert(unit.unit_number, unit);
    }

    let properties = build_custom_properties(spec);

    Ok(SymbolDefinition {
        symbol_id: spec.symbol_id.clone(),
        is_power: false,
        in_bom: true,
        on_board: true,
        pin_names_offset: Some(1.016),
        pin_names_hide: false,
        pin_numbers_hide: false,
        properties,
        shared_graphics: Vec::new(),
        units,
    })
}

fn build_custom_unit<'a>(
    symbol_id: &str,
    unit_spec: &'a CustomUnitSpec,
    seen_units: &mut HashSet<u32>,
    seen_pins: &mut HashSet<&'a str>,
) -> Result<SymbolUnit, CoreError> {
    if unit_spec.unit_number == 0 {
        return Err(CoreError::Validation(format!(
            "custom symbol '{symbol_id}' unit_number must be >= 1"
        )));
    }
    if !seen_units.insert(unit_spec.unit_number) {
        return Err(CoreError::Validation(format!(
            "duplicate unit number {} in custom symbol '{symbol_id}'",
            unit_spec.unit_number
        )));
    }

    let mut unit_pins = Vec::with_capacity(unit_spec.pins.len());
    let left_count = unit_spec.pins.len().div_ceil(2);
    let right_count = unit_spec.pins.len() - left_count;
    let max_side = left_count.max(right_count).max(1);

    let body_half_w = 5.08_f64;
    #[allow(clippy::cast_precision_loss)]
    let body_half_h = ((max_side as f64) * 2.54 / 2.0) + 1.27;
    let pin_len = 2.54_f64;

    for (idx, pin) in unit_spec.pins.iter().enumerate() {
        if pin.number.trim().is_empty() {
            return Err(CoreError::Validation(format!(
                "pin number cannot be empty in custom symbol '{symbol_id}'"
            )));
        }
        if !seen_pins.insert(pin.number.as_str()) {
            return Err(CoreError::Validation(format!(
                "duplicate pin number '{}' in custom symbol '{symbol_id}'",
                pin.number
            )));
        }

        let (x, y, angle) = if idx < left_count {
            #[allow(clippy::cast_precision_loss)]
            let y = ((left_count as f64 - 1.0) / 2.0 - (idx as f64)) * 2.54;
            (-body_half_w - pin_len, y, 0.0)
        } else {
            let r_idx = idx - left_count;
            #[allow(clippy::cast_precision_loss)]
            let y = ((right_count as f64 - 1.0) / 2.0 - (r_idx as f64)) * 2.54;
            (body_half_w + pin_len, y, 180.0)
        };

        unit_pins.push(SymbolPin {
            number: pin.number.clone(),
            name: pin.name.clone(),
            electrical_type: pin.electrical_type,
            graphic_style: PinGraphicStyle::default(),
            at: Point { x, y },
            angle,
            length: pin_len,
            hide: false,
        });
    }

    let body = SymbolGraphic::Rectangle {
        start: Point {
            x: -body_half_w,
            y: body_half_h,
        },
        end: Point {
            x: body_half_w,
            y: -body_half_h,
        },
        stroke: Stroke::default(),
        fill: FillType::Background,
    };

    Ok(SymbolUnit {
        unit_number: unit_spec.unit_number,
        body_style: 1,
        graphics: vec![body],
        pins: unit_pins,
    })
}

fn build_custom_properties(spec: &CustomSymbolSpec) -> BTreeMap<String, SymbolProperty> {
    let default_val = spec
        .symbol_id
        .rsplit_once(':')
        .map_or(spec.symbol_id.as_str(), |(_, name)| name);
    let value = spec.value.as_deref().unwrap_or(default_val);

    let mut properties = BTreeMap::new();
    properties.insert(
        "Reference".into(),
        SymbolProperty {
            name: "Reference".into(),
            value: spec.reference_prefix.clone(),
            at: Point { x: 0.0, y: 5.08 },
            angle: 0.0,
            hide: false,
        },
    );
    properties.insert(
        "Value".into(),
        SymbolProperty {
            name: "Value".into(),
            value: value.to_owned(),
            at: Point { x: 0.0, y: -5.08 },
            angle: 0.0,
            hide: false,
        },
    );
    properties.insert(
        "Footprint".into(),
        SymbolProperty {
            name: "Footprint".into(),
            value: spec.footprint.clone().unwrap_or_default(),
            at: Point { x: 0.0, y: 0.0 },
            angle: 0.0,
            hide: true,
        },
    );
    properties.insert(
        "Datasheet".into(),
        SymbolProperty {
            name: "Datasheet".into(),
            value: spec.datasheet.clone().unwrap_or_default(),
            at: Point { x: 0.0, y: 0.0 },
            angle: 0.0,
            hide: true,
        },
    );
    if let Some(desc) = &spec.description {
        properties.insert(
            "Description".into(),
            SymbolProperty {
                name: "Description".into(),
                value: desc.clone(),
                at: Point { x: 0.0, y: 0.0 },
                angle: 0.0,
                hide: true,
            },
        );
    }
    properties
}
