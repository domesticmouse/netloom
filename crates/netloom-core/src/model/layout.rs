//! Optional 2D Sheet Layout model, kept strictly separate from the electrical Circuit (ADR-0001).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Current schema version for `<board>.layout.yaml`.
pub const LAYOUT_SCHEMA_VERSION: u32 = 1;

const fn default_layout_schema_version() -> u32 {
    LAYOUT_SCHEMA_VERSION
}

/// Optional 2D visual arrangement of Units, wire hints, and Review Pin anchors.
///
/// Deleting or regenerating a `SheetLayout` never alters electrical connectivity,
/// ERC diagnostics, or BOM output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SheetLayout {
    /// Schema version for forward-compatible deserialization.
    #[serde(default = "default_layout_schema_version")]
    pub schema_version: u32,
    /// Unit 2D placements keyed by `Unit::id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub units: BTreeMap<String, UnitPlacement>,
    /// Optional manual wire routing hints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wire_hints: Vec<WireHint>,
    /// Optional visual canvas anchors keyed by `ReviewPin::id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub review_pin_anchors: BTreeMap<String, Point2D>,
}

impl Default for SheetLayout {
    fn default() -> Self {
        Self {
            schema_version: LAYOUT_SCHEMA_VERSION,
            units: BTreeMap::new(),
            wire_hints: Vec::new(),
            review_pin_anchors: BTreeMap::new(),
        }
    }
}

/// A 2D coordinate in schematic canvas space (millimeters).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Point2D {
    /// Horizontal coordinate.
    pub x: f64,
    /// Vertical coordinate.
    pub y: f64,
}

/// 2D placement and orientation of a single Unit on a schematic sheet.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UnitPlacement {
    /// Horizontal position in millimeters.
    pub x: f64,
    /// Vertical position in millimeters.
    pub y: f64,
    /// Rotation angle in degrees (typically multiples of 90).
    #[serde(default)]
    pub rotation_deg: i32,
    /// Whether the symbol is mirrored horizontally.
    #[serde(default)]
    pub mirror_x: bool,
    /// Whether the symbol is mirrored vertically.
    #[serde(default)]
    pub mirror_y: bool,
}

/// Optional manual waypoint hint for routing a Net on the canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WireHint {
    /// Target Net name or ID.
    pub net: String,
    /// Ordered polyline waypoints.
    pub waypoints: Vec<Point2D>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_layout_defaults_schema_version_on_deserialize() {
        let layout: SheetLayout = serde_yaml_ng::from_str("{}\n").unwrap();
        assert_eq!(layout.schema_version, LAYOUT_SCHEMA_VERSION);
    }
}
