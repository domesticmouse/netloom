//! Integration tests for the layout-free Circuit domain model and separate `SheetLayout`.

use netloom_core::model::{
    AssemblyBucket, Block, Circuit, Component, Net, Pin, PinElectricalType, PinState, PowerRail,
    SheetLayout, Sourcing, Unit, UnitPlacement,
};

#[test]
fn multi_unit_component_owns_units_and_pins_while_blocks_own_unit_assignments() {
    let mut circuit = Circuit::new("envelope_follower");
    assert_eq!(circuit.schema_version, 1);
    assert_eq!(circuit.revision, 0);

    circuit
        .blocks
        .push(Block::new("power_supply", None, Some("Dual +/-12V rail")));
    circuit
        .blocks
        .push(Block::new("input_preamp", None, Some("Input buffer stage")));
    circuit.blocks.push(Block::new(
        "precision_fwr",
        Some("input_preamp"),
        Some("Nested child block"),
    ));

    let tl074 = Component::new(
        "U1",
        "Amplifier_Operational:TL074",
        "TL074",
        Some("Package_SO:SOIC-14_3.9x8.7mm_P1.27mm"),
        AssemblyBucket::ExtendedSmd,
        Sourcing {
            lcsc: Some("C6972".into()),
            mpn: Some("TL074CDR".into()),
            manufacturer: Some("Texas Instruments".into()),
            vendor: Some("LCSC".into()),
            vendor_sku: Some("C6972".into()),
            product_url: Some("https://www.lcsc.com/product-detail/C6972.html".into()),
            datasheet_url: Some("https://datasheet.lcsc.com/C6972.pdf".into()),
            datasheet_path: Some("datasheets/C6972.pdf".into()),
            notes: Some("Quad JFET op-amp; 5 units (A-D amps + E power)".into()),
        },
        vec![
            Unit::new(
                1,
                Some("A"),
                Some("input_preamp"),
                vec![
                    Pin::new("3", "+", PinElectricalType::Input),
                    Pin::new("2", "-", PinElectricalType::Input),
                    Pin::new("1", "OUT", PinElectricalType::Output),
                ],
            ),
            Unit::new(
                5,
                Some("E"),
                Some("power_supply"),
                vec![
                    Pin::new("4", "V+", PinElectricalType::PowerIn),
                    Pin::new("11", "V-", PinElectricalType::PowerIn),
                ],
            ),
        ],
    );

    assert!(tl074.id.starts_with("cmp_"));
    assert_eq!(tl074.units.len(), 2);
    assert_eq!(tl074.units[0].pins.len(), 3);
    assert_eq!(tl074.units[0].block.as_deref(), Some("input_preamp"));
    assert_eq!(tl074.units[1].block.as_deref(), Some("power_supply"));
    assert_eq!(tl074.units[0].pins[0].state, PinState::Floating);

    circuit.components.push(tl074);
    circuit.nets.push(Net::power_rail(
        "+12V",
        Some("Power"),
        netloom_core::model::PowerRailDrive::External,
    ));
    circuit.nets.push(Net::new("PRE", None));

    // Verify PinState transitions (Connected and NoConnect)
    circuit.components[0].units[0].pins[0].state = PinState::Connected { net: "PRE".into() };
    circuit.components[0].units[0].pins[1].state = PinState::NoConnect;

    // Lossless YAML round-trip
    let yaml = serde_yaml_ng::to_string(&circuit).expect("serialize circuit to YAML");
    let decoded: Circuit = serde_yaml_ng::from_str(&yaml).expect("deserialize circuit from YAML");
    assert_eq!(circuit, decoded);
    assert_eq!(
        decoded.nets[0].power_rail,
        Some(PowerRail {
            drive: netloom_core::model::PowerRailDrive::External,
        })
    );
}

#[test]
fn sheet_layout_is_strictly_separate_from_circuit() {
    let mut layout = SheetLayout::default();
    assert_eq!(layout.schema_version, 1);

    layout.units.insert(
        "unt_01jtest".into(),
        UnitPlacement {
            x: 100.0,
            y: 50.0,
            rotation_deg: 90,
            mirror_x: false,
            mirror_y: false,
        },
    );

    let yaml = serde_yaml_ng::to_string(&layout).expect("serialize layout");
    let decoded: SheetLayout = serde_yaml_ng::from_str(&yaml).expect("deserialize layout");
    assert_eq!(layout, decoded);
}
