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
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if `symbol_id` is empty, `units` is empty, any unit number
/// is invalid or duplicated, or any unit has duplicate or empty pin numbers.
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
        power_scope: None,
        in_bom: true,
        on_board: true,
        pin_names_offset: Some(1.016),
        pin_names_hide: false,
        pin_numbers_hide: false,
        properties,
        shared_graphics: Vec::new(),
        shared_pins: Vec::new(),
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
    #[expect(
        clippy::cast_precision_loss,
        reason = "coordinate/index values fit well within f64/f32 mantissa precision"
    )]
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
            #[expect(
                clippy::cast_precision_loss,
                reason = "coordinate/index values fit well within f64/f32 mantissa precision"
            )]
            let y = ((left_count as f64 - 1.0) / 2.0 - (idx as f64)) * 2.54;
            (-body_half_w - pin_len, y, 0.0)
        } else {
            let r_idx = idx - left_count;
            #[expect(
                clippy::cast_precision_loss,
                reason = "coordinate/index values fit well within f64/f32 mantissa precision"
            )]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PinElectricalType;

    fn pin(number: &str, name: &str) -> PinSpec {
        PinSpec {
            number: number.into(),
            name: name.into(),
            electrical_type: PinElectricalType::Passive,
        }
    }

    #[test]
    fn custom_symbol_spec_defaults_reference_prefix_to_u() {
        let json = r#"{
            "symbol_id": "Custom:TestIC",
            "units": [{ "unit_number": 1, "pins": [] }]
        }"#;
        let spec: CustomSymbolSpec = serde_json::from_str(json).unwrap();
        assert_eq!(spec.reference_prefix, "U");
    }

    #[test]
    fn materialize_custom_symbol_places_five_pins_body_and_properties_deterministically() {
        let spec = CustomSymbolSpec {
            symbol_id: "Custom:FivePin".into(),
            reference_prefix: "U".into(),
            value: None,
            footprint: Some("Package_SO:SOIC-8".into()),
            datasheet: Some("https://example.invalid/ds.pdf".into()),
            description: Some("Five-pin test symbol".into()),
            units: vec![CustomUnitSpec {
                unit_number: 1,
                pins: vec![
                    pin("1", "IN1"),
                    pin("2", "IN2"),
                    pin("3", "IN3"),
                    pin("4", "OUT1"),
                    pin("5", "OUT2"),
                ],
            }],
        };

        let def = materialize_custom_symbol(&spec).unwrap();
        let unit = def.units.get(&1).unwrap();

        // Body: max_side = 3 -> body_half_h = (3 * 2.54 / 2.0) + 1.27 = 5.08
        assert_eq!(unit.graphics.len(), 1);
        match &unit.graphics[0] {
            SymbolGraphic::Rectangle { start, end, .. } => {
                assert!((start.x - (-5.08)).abs() < 1e-9, "start.x={}", start.x);
                assert!((start.y - 5.08).abs() < 1e-9, "start.y={}", start.y);
                assert!((end.x - 5.08).abs() < 1e-9, "end.x={}", end.x);
                assert!((end.y - (-5.08)).abs() < 1e-9, "end.y={}", end.y);
            }
            other => panic!("expected rectangle body, got {other:?}"),
        }

        // Left side: 3 pins at x = -5.08 - 2.54 = -7.62, y = 2.54, 0.0, -2.54, angle = 0.0
        // Right side: 2 pins at x = +5.08 + 2.54 = 7.62, y = 1.27, -1.27, angle = 180.0
        let expected = [
            ("1", -7.62_f64, 2.54_f64, 0.0_f64),
            ("2", -7.62, 0.0, 0.0),
            ("3", -7.62, -2.54, 0.0),
            ("4", 7.62, 1.27, 180.0),
            ("5", 7.62, -1.27, 180.0),
        ];
        assert_eq!(unit.pins.len(), expected.len());
        for (actual, (num, ex, ey, eang)) in unit.pins.iter().zip(expected) {
            assert_eq!(actual.number, num);
            assert!(
                (actual.at.x - ex).abs() < 1e-9,
                "pin {num} x={}",
                actual.at.x
            );
            assert!(
                (actual.at.y - ey).abs() < 1e-9,
                "pin {num} y={}",
                actual.at.y
            );
            assert!(
                (actual.angle - eang).abs() < 1e-9,
                "pin {num} angle={}",
                actual.angle
            );
        }

        // Properties: Reference at (0, 5.08), Value at (0, -5.08)
        let ref_prop = def.properties.get("Reference").unwrap();
        assert_eq!(ref_prop.value, "U");
        assert!((ref_prop.at.y - 5.08).abs() < 1e-9);
        let val_prop = def.properties.get("Value").unwrap();
        assert_eq!(val_prop.value, "FivePin");
        assert!((val_prop.at.y - (-5.08)).abs() < 1e-9);
    }

    #[test]
    fn materialize_custom_symbol_three_right_pins_checks_right_side_stride() {
        let spec = CustomSymbolSpec {
            symbol_id: "Custom:SixPin".into(),
            reference_prefix: "U".into(),
            value: Some("Six".into()),
            footprint: None,
            datasheet: None,
            description: None,
            units: vec![CustomUnitSpec {
                unit_number: 1,
                pins: (1..=6)
                    .map(|i| pin(&i.to_string(), &format!("P{i}")))
                    .collect(),
            }],
        };

        let def = materialize_custom_symbol(&spec).unwrap();
        let unit = def.units.get(&1).unwrap();
        // Right pins 4, 5, 6 at y = 2.54, 0.0, -2.54
        let right_ys: Vec<f64> = unit.pins[3..].iter().map(|p| p.at.y).collect();
        for (actual, expected) in right_ys.iter().zip([2.54, 0.0, -2.54]) {
            assert!(
                (actual - expected).abs() < 1e-9,
                "actual={actual} expected={expected}"
            );
        }
    }
}
