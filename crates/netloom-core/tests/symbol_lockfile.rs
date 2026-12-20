//! Integration tests for KiCad 10 `.kicad_sym` parsing, `extends` inheritance flattening,
//! inline custom symbol materialization, deterministic lockfile serialization, and multi-source
//! symbol resolution.

use std::fs;

use netloom_core::engine::execute_with_symbols;
use netloom_core::error::{CoreError, ErrorCode};
use netloom_core::model::{
    AssemblyBucket, Circuit, Component, PinElectricalType, PinState, PowerRail, Sourcing,
};
use netloom_core::protocol::{BatchOp, ExecutionMode, PinSpec, Request, ResponseData, UnitSpec};
use netloom_core::symbol::{
    CustomSymbolSpec, CustomUnitSpec, PWR_FLAG_SYMBOL_ID, PowerScope, SymbolGraphic, SymbolLibrary,
    SymbolRefreshOptions, materialize_custom_symbol, refresh_lockfile,
};
use tempfile::TempDir;

/// Realistic KiCad 10 `Amplifier_Operational.kicad_sym` excerpt with `LM2902` (5 units, 14 pins)
/// and `TL074` extending `LM2902`.
const AMPLIFIER_OP_FIXTURE: &str = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(generator_version "9.0")
	(symbol "LM2902"
		(pin_names
			(offset 0.127)
		)
		(exclude_from_sim no)
		(in_bom yes)
		(on_board yes)
		(property "Reference" "U"
			(at 0 5.08 0)
			(effects (font (size 1.27 1.27)))
		)
		(property "Value" "LM2902"
			(at 0 -5.08 0)
			(effects (font (size 1.27 1.27)))
		)
		(property "Footprint" ""
			(at 0 0 0)
			(effects (font (size 1.27 1.27)) (hide yes))
		)
		(property "Datasheet" "http://www.ti.com/lit/ds/symlink/lm2902-n.pdf"
			(at 0 0 0)
			(effects (font (size 1.27 1.27)) (hide yes))
		)
		(property "Description" "Low-Power, Quad-Operational Amplifiers"
			(at 0 0 0)
			(effects (font (size 1.27 1.27)) (hide yes))
		)
		(symbol "LM2902_1_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin output line (at 7.62 0 180) (length 2.54)
				(name "" (effects (font (size 1.27 1.27))))
				(number "1" (effects (font (size 1.27 1.27))))
			)
			(pin input line (at -7.62 -2.54 0) (length 2.54)
				(name "-" (effects (font (size 1.27 1.27))))
				(number "2" (effects (font (size 1.27 1.27))))
			)
			(pin input line (at -7.62 2.54 0) (length 2.54)
				(name "+" (effects (font (size 1.27 1.27))))
				(number "3" (effects (font (size 1.27 1.27))))
			)
		)
		(symbol "LM2902_2_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin input line (at -7.62 2.54 0) (length 2.54)
				(name "+" (effects (font (size 1.27 1.27))))
				(number "5" (effects (font (size 1.27 1.27))))
			)
			(pin input line (at -7.62 -2.54 0) (length 2.54)
				(name "-" (effects (font (size 1.27 1.27))))
				(number "6" (effects (font (size 1.27 1.27))))
			)
			(pin output line (at 7.62 0 180) (length 2.54)
				(name "" (effects (font (size 1.27 1.27))))
				(number "7" (effects (font (size 1.27 1.27))))
			)
		)
		(symbol "LM2902_3_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin output line (at 7.62 0 180) (length 2.54)
				(name "" (effects (font (size 1.27 1.27))))
				(number "8" (effects (font (size 1.27 1.27))))
			)
			(pin input line (at -7.62 -2.54 0) (length 2.54)
				(name "-" (effects (font (size 1.27 1.27))))
				(number "9" (effects (font (size 1.27 1.27))))
			)
			(pin input line (at -7.62 2.54 0) (length 2.54)
				(name "+" (effects (font (size 1.27 1.27))))
				(number "10" (effects (font (size 1.27 1.27))))
			)
		)
		(symbol "LM2902_4_1"
			(polyline
				(pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08))
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin input line (at -7.62 2.54 0) (length 2.54)
				(name "+" (effects (font (size 1.27 1.27))))
				(number "12" (effects (font (size 1.27 1.27))))
			)
			(pin input line (at -7.62 -2.54 0) (length 2.54)
				(name "-" (effects (font (size 1.27 1.27))))
				(number "13" (effects (font (size 1.27 1.27))))
			)
			(pin output line (at 7.62 0 180) (length 2.54)
				(name "" (effects (font (size 1.27 1.27))))
				(number "14" (effects (font (size 1.27 1.27))))
			)
		)
		(symbol "LM2902_5_1"
			(pin power_in line (at -2.54 7.62 270) (length 3.81)
				(name "V+" (effects (font (size 1.27 1.27))))
				(number "4" (effects (font (size 1.27 1.27))))
			)
			(pin power_in line (at -2.54 -7.62 90) (length 3.81)
				(name "V-" (effects (font (size 1.27 1.27))))
				(number "11" (effects (font (size 1.27 1.27))))
			)
		)
	)
	(symbol "TL074"
		(extends "LM2902")
		(property "Reference" "U"
			(at 0 5.08 0)
			(effects (font (size 1.27 1.27)))
		)
		(property "Value" "TL074"
			(at 0 -5.08 0)
			(effects (font (size 1.27 1.27)))
		)
		(property "Datasheet" "http://www.ti.com/lit/ds/symlink/tl071.pdf"
			(at 0 0 0)
			(effects (font (size 1.27 1.27)) (hide yes))
		)
		(property "Description" "Quad Low-Noise JFET-Input Operational Amplifiers"
			(at 0 0 0)
			(effects (font (size 1.27 1.27)) (hide yes))
		)
	)
)
"#;

#[test]
fn parses_and_flattens_tl074_extending_lm2902_with_all_units_pins_and_geometry() {
    let lib = SymbolLibrary::parse_with_lib_prefix(AMPLIFIER_OP_FIXTURE, "Amplifier_Operational")
        .expect("parse Amplifier_Operational library");

    let tl074 = lib
        .get("Amplifier_Operational:TL074")
        .expect("TL074 must exist");

    // Flattened properties override parent's Value/Datasheet/Description while preserving Reference
    assert_eq!(tl074.property_value("Reference"), Some("U"));
    assert_eq!(tl074.property_value("Value"), Some("TL074"));
    assert_eq!(
        tl074.property_value("Datasheet"),
        Some("http://www.ti.com/lit/ds/symlink/tl071.pdf")
    );
    assert_eq!(tl074.pin_names_offset, Some(0.127));

    // All 5 units inherited and flattened
    assert_eq!(tl074.units.len(), 5);

    let unit1 = tl074.units.get(&1).expect("unit 1");
    assert_eq!(unit1.graphics.len(), 1);
    assert!(matches!(unit1.graphics[0], SymbolGraphic::Polyline { .. }));
    assert_eq!(unit1.pins.len(), 3);
    assert_eq!(unit1.pins[0].number, "1");
    assert_eq!(unit1.pins[0].electrical_type, PinElectricalType::Output);
    assert_eq!(unit1.pins[1].number, "2");
    assert_eq!(unit1.pins[1].name, "-");
    assert_eq!(unit1.pins[1].electrical_type, PinElectricalType::Input);
    assert_eq!(unit1.pins[2].number, "3");
    assert_eq!(unit1.pins[2].name, "+");
    assert_eq!(unit1.pins[2].electrical_type, PinElectricalType::Input);

    let unit5 = tl074.units.get(&5).expect("unit 5 (power)");
    assert_eq!(unit5.pins.len(), 2);
    assert_eq!(unit5.pins[0].number, "4");
    assert_eq!(unit5.pins[0].name, "V+");
    assert_eq!(unit5.pins[0].electrical_type, PinElectricalType::PowerIn);
    assert_eq!(unit5.pins[1].number, "11");
    assert_eq!(unit5.pins[1].name, "V-");
    assert_eq!(unit5.pins[1].electrical_type, PinElectricalType::PowerIn);

    // Total 14 pins across all 5 units
    let total_pins: usize = tl074.units.values().map(|u| u.pins.len()).sum();
    assert_eq!(total_pins, 14);

    // Serialized flattened lockfile has zero `(extends ...)` and round-trips cleanly
    let lockfile_text = lib.to_kicad_sym();
    assert!(!lockfile_text.contains("(extends"));
    assert!(lockfile_text.contains("(symbol \"Amplifier_Operational:TL074\""));
    assert!(lockfile_text.contains("(symbol \"Amplifier_Operational:TL074_5_1\""));

    let reparsed = SymbolLibrary::parse(&lockfile_text).expect("reparse flattened lockfile");
    let tl074_again = reparsed
        .get("Amplifier_Operational:TL074")
        .expect("TL074 in reparsed lockfile");
    assert_eq!(tl074_again.units.len(), 5);
    assert_eq!(
        tl074_again
            .units
            .values()
            .map(|u| u.pins.len())
            .sum::<usize>(),
        14
    );
}

#[test]
fn parses_shared_unit_0_geometry_and_all_shape_primitives() {
    let sym = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "MultiShape"
		(property "Reference" "D" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(property "Value" "MultiShape" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(symbol "MultiShape_0_1"
			(rectangle (start -1.016 -2.54) (end 1.016 2.54)
				(stroke (width 0.254) (type default))
				(fill (type none))
			)
			(circle (center 0 0) (radius 1.27)
				(stroke (width 0.254) (type default))
				(fill (type outline))
			)
			(arc (start -1.27 0) (mid 0 1.27) (end 1.27 0)
				(stroke (width 0.254) (type default))
				(fill (type none))
			)
			(bezier
				(pts (xy 0 0) (xy 1 2) (xy 2 2) (xy 3 0))
				(stroke (width 0.254) (type default))
				(fill (type none))
			)
			(text "IN" (at 0 1.27 0) (effects (font (size 1.27 1.27))))
		)
		(symbol "MultiShape_1_1"
			(pin passive line (at 0 3.81 270) (length 1.27)
				(name "~" (effects (font (size 1.27 1.27))))
				(number "1" (effects (font (size 1.27 1.27))))
			)
			(pin bidirectional line (at 0 -3.81 90) (length 1.27)
				(name "IO" (effects (font (size 1.27 1.27))))
				(number "2" (effects (font (size 1.27 1.27))))
			)
		)
	)
)"#;

    let lib = SymbolLibrary::parse_with_lib_prefix(sym, "Device").expect("parse MultiShape");
    let def = lib.get("Device:MultiShape").expect("Device:MultiShape");
    assert_eq!(def.shared_graphics.len(), 5);
    assert!(matches!(
        def.shared_graphics[0],
        SymbolGraphic::Rectangle { .. }
    ));
    assert!(matches!(
        def.shared_graphics[1],
        SymbolGraphic::Circle { .. }
    ));
    assert!(matches!(def.shared_graphics[2], SymbolGraphic::Arc { .. }));
    assert!(matches!(
        def.shared_graphics[3],
        SymbolGraphic::Bezier { .. }
    ));
    assert!(matches!(def.shared_graphics[4], SymbolGraphic::Text { .. }));
    assert_eq!(def.units.len(), 1);
    assert_eq!(def.units[&1].pins.len(), 2);
    assert_eq!(
        def.units[&1].pins[1].electrical_type,
        PinElectricalType::Bidirectional
    );
}

#[test]
fn detects_extends_inheritance_cycle() {
    let cyclic = r#"(kicad_symbol_lib
	(version 20241209)
	(symbol "A" (extends "B"))
	(symbol "B" (extends "A"))
)"#;
    let err = SymbolLibrary::parse(cyclic).expect_err("must reject cycle");
    assert!(matches!(err, CoreError::Validation(_)));
}

#[test]
fn materializes_inline_pin_only_custom_symbol_and_round_trips() {
    let spec = CustomSymbolSpec {
        symbol_id: "Custom:PJ398SM".into(),
        reference_prefix: "J".into(),
        value: Some("PJ398SM".into()),
        footprint: Some("Connector_Audio:Jack_3.5mm_QingPu_WQP-PJ398SM_Vertical".into()),
        datasheet: None,
        description: Some("3.5mm Eurorack switched mono jack".into()),
        units: vec![CustomUnitSpec {
            unit_number: 1,
            pins: vec![
                PinSpec {
                    number: "T".into(),
                    name: "TIP".into(),
                    electrical_type: PinElectricalType::Passive,
                },
                PinSpec {
                    number: "TN".into(),
                    name: "SWITCH".into(),
                    electrical_type: PinElectricalType::Passive,
                },
                PinSpec {
                    number: "S".into(),
                    name: "SLEEVE".into(),
                    electrical_type: PinElectricalType::Passive,
                },
            ],
        }],
    };

    let def = materialize_custom_symbol(&spec).expect("materialize custom symbol");
    assert_eq!(def.symbol_id, "Custom:PJ398SM");
    assert_eq!(def.property_value("Reference"), Some("J"));
    assert_eq!(def.property_value("Value"), Some("PJ398SM"));
    assert_eq!(def.units.len(), 1);
    assert_eq!(def.units[&1].pins.len(), 3);
    assert!(
        def.units[&1]
            .graphics
            .iter()
            .any(|g| matches!(g, SymbolGraphic::Rectangle { .. }))
    );

    let mut lib = SymbolLibrary::new();
    lib.insert(def);
    let text = lib.to_kicad_sym();
    let reparsed = SymbolLibrary::parse(&text).expect("reparse custom symbol lockfile");
    let def2 = reparsed.get("Custom:PJ398SM").expect("reparsed custom");
    assert_eq!(def2.units[&1].pins.len(), 3);
    assert_eq!(def2.units[&1].pins[0].number, "T");
    assert_eq!(def2.units[&1].pins[0].name, "TIP");
}

#[test]
fn refreshes_lockfile_deterministically_from_kicad_dir_local_file_and_inline_custom() {
    let dir = TempDir::new().expect("temp dir");
    let kicad_dir = dir.path().join("kicad_libs");
    fs::create_dir_all(&kicad_dir).expect("mkdir kicad_libs");
    fs::write(
        kicad_dir.join("Amplifier_Operational.kicad_sym"),
        AMPLIFIER_OP_FIXTURE,
    )
    .expect("write Amplifier_Operational.kicad_sym");

    // Project-local .kicad_sym file (e.g., LCSC/EasyEDA exported symbol)
    let local_sym_path = dir.path().join("EasyEDA_Parts.kicad_sym");
    let local_sym_content = r#"(kicad_symbol_lib
	(version 20241209)
	(generator "easyeda2kicad")
	(symbol "LM13700M"
		(property "Reference" "U" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(property "Value" "LM13700M" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(symbol "LM13700M_1_1"
			(rectangle (start -5.08 -5.08) (end 5.08 5.08)
				(stroke (width 0.254) (type default))
				(fill (type background))
			)
			(pin input line (at -7.62 2.54 0) (length 2.54)
				(name "I_ABC" (effects (font (size 1.27 1.27))))
				(number "1" (effects (font (size 1.27 1.27))))
			)
			(pin output line (at 7.62 0 180) (length 2.54)
				(name "OUT" (effects (font (size 1.27 1.27))))
				(number "5" (effects (font (size 1.27 1.27))))
			)
		)
	)
)"#;
    fs::write(&local_sym_path, local_sym_content).expect("write local .kicad_sym");

    let mut circuit = Circuit::new("env_follower");
    circuit.components.push(Component::new(
        "U1",
        "Amplifier_Operational:TL074",
        "TL074",
        Some("Package_SO:SOIC-14_3.9x8.7mm_P1.27mm"),
        AssemblyBucket::ExtendedSmd,
        Sourcing::default(),
        Vec::new(),
    ));

    let options = SymbolRefreshOptions {
        kicad_lib_dirs: vec![kicad_dir],
        local_sym_files: vec![local_sym_path],
        custom_symbols: vec![CustomSymbolSpec {
            symbol_id: "Custom:PJ398SM".into(),
            reference_prefix: "J".into(),
            value: Some("PJ398SM".into()),
            footprint: None,
            datasheet: None,
            description: None,
            units: vec![CustomUnitSpec {
                unit_number: 1,
                pins: vec![
                    PinSpec {
                        number: "T".into(),
                        name: "TIP".into(),
                        electrical_type: PinElectricalType::Passive,
                    },
                    PinSpec {
                        number: "S".into(),
                        name: "SLEEVE".into(),
                        electrical_type: PinElectricalType::Passive,
                    },
                ],
            }],
        }],
        requested_symbols: vec!["EasyEDA_Parts:LM13700M".into()],
        skip_malformed: false,
    };

    let (lockfile1, report1) =
        refresh_lockfile(&SymbolLibrary::new(), &circuit, &options).expect("first refresh");
    assert_eq!(report1.total_locked, 3);
    assert!(lockfile1.get("Amplifier_Operational:TL074").is_some());
    assert!(lockfile1.get("EasyEDA_Parts:LM13700M").is_some());
    assert!(lockfile1.get("Custom:PJ398SM").is_some());

    // Deterministic output on repeated refresh
    let (lockfile2, _) = refresh_lockfile(&lockfile1, &circuit, &options).expect("second refresh");
    assert_eq!(lockfile1.to_kicad_sym(), lockfile2.to_kicad_sym());

    // 100% offline refresh with no external library dirs preserves existing locked symbols
    let offline_options = SymbolRefreshOptions::default();
    let (offline_lockfile, offline_report) =
        refresh_lockfile(&lockfile1, &circuit, &offline_options).expect("offline refresh");
    assert_eq!(offline_report.total_locked, 3);
    assert_eq!(offline_lockfile.to_kicad_sym(), lockfile1.to_kicad_sym());
}

#[test]
fn add_component_from_locked_symbol_eagerly_instantiates_all_five_tl074_units_and_pins() {
    let mut symbols =
        SymbolLibrary::parse_with_lib_prefix(AMPLIFIER_OP_FIXTURE, "Amplifier_Operational")
            .expect("parse fixture");
    let mut circuit = Circuit::new("envelope_follower");

    let resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: vec![
                BatchOp::AddBlock {
                    name: "input_preamp".into(),
                    parent_block: None,
                    description: None,
                },
                BatchOp::AddBlock {
                    name: "power_supply".into(),
                    parent_block: None,
                    description: None,
                },
                BatchOp::AddComponent {
                    refdes: "U1".into(),
                    symbol_id: "Amplifier_Operational:TL074".into(),
                    value: "TL074".into(),
                    footprint: Some("Package_SO:SOIC-14_3.9x8.7mm_P1.27mm".into()),
                    assembly_bucket: AssemblyBucket::ExtendedSmd,
                    sourcing: Sourcing::default(),
                    // Assign only units 1 and 5 to blocks; all 5 units & 14 pins must be eagerly created!
                    units: vec![
                        UnitSpec {
                            unit_number: 1,
                            name: None,
                            block: Some("input_preamp".into()),
                            pins: Vec::new(),
                        },
                        UnitSpec {
                            unit_number: 5,
                            name: None,
                            block: Some("power_supply".into()),
                            pins: Vec::new(),
                        },
                    ],
                },
                BatchOp::AddNet {
                    name: "PRE".into(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::AddNet {
                    name: "+12V".into(),
                    net_class: Some("Power".into()),
                    power_rail: Some(PowerRail {
                        drive: netloom_core::model::PowerRailDrive::External,
                    }),
                },
                BatchOp::ConnectPin {
                    pin: "U1.3".into(),
                    net: "PRE".into(),
                },
                BatchOp::ConnectPin {
                    pin: "U1.4".into(),
                    net: "+12V".into(),
                },
            ],
        },
        ExecutionMode::Headless,
    );

    assert!(resp.ok, "expected ok response, got: {resp:?}");
    let u1 = &circuit.components[0];
    assert_eq!(
        u1.units.len(),
        5,
        "all 5 TL074 units must be eagerly created"
    );
    assert_eq!(u1.units[0].unit_number, 1);
    assert_eq!(u1.units[0].name.as_deref(), Some("A"));
    assert_eq!(u1.units[0].block.as_deref(), Some("input_preamp"));
    assert_eq!(u1.units[4].unit_number, 5);
    assert_eq!(u1.units[4].name.as_deref(), Some("E"));
    assert_eq!(u1.units[4].block.as_deref(), Some("power_supply"));

    let total_pins: usize = u1.units.iter().map(|u| u.pins.len()).sum();
    assert_eq!(total_pins, 14);

    // Pin 3 on Unit 1 is '+' (Input) and connected to PRE
    let pin3 = u1.units[0]
        .pins
        .iter()
        .find(|p| p.number == "3")
        .expect("pin 3");
    assert_eq!(pin3.name, "+");
    assert_eq!(pin3.electrical_type, PinElectricalType::Input);
    assert_eq!(pin3.state, PinState::Connected { net: "PRE".into() });

    // Pin 4 on Unit 5 is 'V+' (PowerIn) and connected to +12V
    let pin4 = u1.units[4]
        .pins
        .iter()
        .find(|p| p.number == "4")
        .expect("pin 4");
    assert_eq!(pin4.name, "V+");
    assert_eq!(pin4.electrical_type, PinElectricalType::PowerIn);
    assert_eq!(pin4.state, PinState::Connected { net: "+12V".into() });
}

#[test]
fn add_component_without_units_fails_not_found_when_symbol_is_not_locked() {
    let mut symbols = SymbolLibrary::new();
    let mut circuit = Circuit::new("demo");

    let resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::Batch {
            save: false,
            expected_revision: Some(0),
            ops: vec![BatchOp::AddComponent {
                refdes: "U1".into(),
                symbol_id: "Amplifier_Operational:TL074".into(),
                value: "TL074".into(),
                footprint: None,
                assembly_bucket: AssemblyBucket::ExtendedSmd,
                sourcing: Sourcing::default(),
                units: Vec::new(),
            }],
        },
        ExecutionMode::Headless,
    );

    assert!(!resp.ok);
    assert_eq!(resp.error.expect("error").code, ErrorCode::NotFound);
    assert_eq!(circuit.components.len(), 0);
}

#[test]
fn symbol_refresh_request_updates_lockfile_and_returns_report() {
    let dir = TempDir::new().expect("temp dir");
    let kicad_dir = dir.path().join("kicad_libs");
    fs::create_dir_all(&kicad_dir).expect("mkdir");
    fs::write(
        kicad_dir.join("Amplifier_Operational.kicad_sym"),
        AMPLIFIER_OP_FIXTURE,
    )
    .expect("write fixture");

    let mut symbols = SymbolLibrary::new();
    let mut circuit = Circuit::new("demo");

    let resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::SymbolRefresh {
            kicad_lib_dirs: vec![kicad_dir.to_string_lossy().into_owned()],
            local_sym_files: Vec::new(),
            custom_symbols: Vec::new(),
            requested_symbols: vec!["Amplifier_Operational:TL074".into()],
            skip_malformed: false,
        },
        ExecutionMode::Headless,
    );

    assert!(resp.ok, "expected ok response, got: {resp:?}");
    let Some(ResponseData::SymbolRefresh(report)) = resp.data else {
        panic!("expected SymbolRefresh response data");
    };
    assert_eq!(report.total_locked, 1);
    assert_eq!(report.refreshed, vec!["Amplifier_Operational:TL074"]);
    assert!(symbols.get("Amplifier_Operational:TL074").is_some());
}

const POWER_FLAG_FIXTURE: &str = r##"(kicad_symbol_lib
	(version 20241209)
	(generator "kicad_symbol_editor")
	(symbol "PWR_FLAG"
		(power global)
		(pin_numbers (hide yes))
		(pin_names (offset 0) (hide yes))
		(exclude_from_sim no)
		(in_bom yes)
		(on_board yes)
		(property "Reference" "#FLG" (at 0 1.905 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "Value" "PWR_FLAG" (at 0 3.81 0) (effects (font (size 1.27 1.27))))
		(property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "Description" "Special symbol for telling ERC where power comes from" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "ki_keywords" "flag power" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(symbol "PWR_FLAG_0_0"
			(pin power_out line (at 0 0 90) (length 0)
				(name "" (effects (font (size 1.27 1.27))))
				(number "1" (effects (font (size 1.27 1.27))))
			)
		)
		(symbol "PWR_FLAG_0_1"
			(polyline
				(pts (xy 0 0) (xy 0 1.27) (xy -1.016 1.905) (xy 0 2.54) (xy 1.016 1.905) (xy 0 1.27))
				(stroke (width 0) (type default))
				(fill (type none))
			)
		)
	)
	(symbol "LOCAL_RAIL"
		(power local)
		(property "Reference" "#PWR" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "Value" "LOCAL_RAIL" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(symbol "LOCAL_RAIL_0_0"
			(pin power_in line (at 0 0 90) (length 0)
				(name "LOCAL_RAIL" (effects (font (size 1.27 1.27))))
				(number "1" (effects (font (size 1.27 1.27))))
			)
		)
	)
)"##;

#[test]
fn power_scope_and_shared_pins_roundtrip_without_spurious_unit_1_subsymbol() {
    let lib = SymbolLibrary::parse_with_lib_prefix(POWER_FLAG_FIXTURE, "power")
        .expect("parse power library");

    let pwr_flag = lib.get(PWR_FLAG_SYMBOL_ID).expect("power:PWR_FLAG");
    assert!(pwr_flag.is_power());
    assert_eq!(pwr_flag.power_scope, Some(PowerScope::Global));
    assert!(pwr_flag.in_bom);
    assert!(pwr_flag.on_board);
    assert_eq!(pwr_flag.shared_pins.len(), 1);
    assert_eq!(pwr_flag.units[&1].pins.len(), 0);
    assert_eq!(pwr_flag.unit_pins(1).count(), 1);
    assert_eq!(pwr_flag.property_value("ki_keywords"), Some("flag power"));

    let local_rail = lib.get("power:LOCAL_RAIL").expect("power:LOCAL_RAIL");
    assert!(local_rail.is_power());
    assert_eq!(local_rail.power_scope, Some(PowerScope::Local));
    assert_eq!(local_rail.shared_pins.len(), 1);

    let serialized = lib.to_kicad_sym();
    assert!(serialized.contains("(power global)"));
    assert!(serialized.contains("(power local)"));
    assert!(serialized.contains("\"power:PWR_FLAG_0_0\""));
    assert!(serialized.contains("\"power:PWR_FLAG_0_1\""));
    assert!(!serialized.contains("PWR_FLAG_1_1"));
    assert!(!serialized.contains("LOCAL_RAIL_1_1"));

    let reparsed = SymbolLibrary::parse(&serialized).expect("reparse serialized lockfile");
    let pwr_flag2 = reparsed.get(PWR_FLAG_SYMBOL_ID).expect("reparsed PWR_FLAG");
    assert_eq!(pwr_flag2.power_scope, Some(PowerScope::Global));
    assert_eq!(pwr_flag2.shared_pins.len(), 1);
    assert_eq!(pwr_flag2.units[&1].pins.len(), 0);
    assert_eq!(pwr_flag2.property_value("ki_keywords"), Some("flag power"));

    let local2 = reparsed
        .get("power:LOCAL_RAIL")
        .expect("reparsed LOCAL_RAIL");
    assert_eq!(local2.power_scope, Some(PowerScope::Local));
    assert_eq!(local2.shared_pins.len(), 1);
}

#[test]
fn refresh_lockfile_best_effort_locks_pwr_flag_from_kicad_dir_and_preserves_offline() {
    let dir = TempDir::new().expect("temp dir");
    let kicad_dir = dir.path().join("kicad_libs");
    fs::create_dir_all(&kicad_dir).expect("mkdir kicad_libs");
    fs::write(kicad_dir.join("power.kicad_sym"), POWER_FLAG_FIXTURE)
        .expect("write power.kicad_sym");

    // Circuit with zero externally driven power rails still locks power:PWR_FLAG when present.
    let circuit = Circuit::new("empty_board");
    let options = SymbolRefreshOptions {
        kicad_lib_dirs: vec![kicad_dir],
        ..SymbolRefreshOptions::default()
    };

    let (lockfile, report) =
        refresh_lockfile(&SymbolLibrary::new(), &circuit, &options).expect("refresh with power");
    assert_eq!(report.total_locked, 1);
    assert_eq!(report.refreshed, vec![PWR_FLAG_SYMBOL_ID]);
    assert!(lockfile.get(PWR_FLAG_SYMBOL_ID).is_some());

    // Offline refresh preserves already-locked power:PWR_FLAG.
    let (offline_lockfile, offline_report) =
        refresh_lockfile(&lockfile, &circuit, &SymbolRefreshOptions::default())
            .expect("offline refresh");
    assert_eq!(offline_report.total_locked, 1);
    assert_eq!(offline_report.preserved, vec![PWR_FLAG_SYMBOL_ID]);
    assert!(offline_lockfile.get(PWR_FLAG_SYMBOL_ID).is_some());
}

#[test]
fn refresh_lockfile_locks_pwr_flag_from_local_sym_file_and_skips_missing_or_malformed() {
    let dir = TempDir::new().expect("temp dir");
    let local_power = dir.path().join("power.kicad_sym");
    fs::write(&local_power, POWER_FLAG_FIXTURE).expect("write local power.kicad_sym");

    let circuit = Circuit::new("local_board");
    let (lockfile, report) = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            local_sym_files: vec![local_power],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect("refresh from local power.kicad_sym");
    assert_eq!(report.total_locked, 1);
    assert_eq!(report.refreshed, vec![PWR_FLAG_SYMBOL_ID]);
    assert!(lockfile.get(PWR_FLAG_SYMBOL_ID).is_some());

    // Missing power.kicad_sym in kicad_lib_dirs skips silently.
    let empty_dir = dir.path().join("empty_kicad");
    fs::create_dir_all(&empty_dir).expect("mkdir empty_kicad");
    let (empty_lockfile, empty_report) = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            kicad_lib_dirs: vec![empty_dir],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect("missing power.kicad_sym must skip silently");
    assert_eq!(empty_report.total_locked, 0);
    assert!(empty_lockfile.get(PWR_FLAG_SYMBOL_ID).is_none());

    // Malformed power.kicad_sym in kicad_lib_dirs skips silently during optional lookup.
    let bad_dir = dir.path().join("bad_kicad");
    fs::create_dir_all(&bad_dir).expect("mkdir bad_kicad");
    fs::write(
        bad_dir.join("power.kicad_sym"),
        "(not valid kicad_symbol_lib",
    )
    .expect("write malformed power.kicad_sym");
    let (bad_lockfile, bad_report) = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            kicad_lib_dirs: vec![bad_dir],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect("malformed power.kicad_sym must skip silently");
    assert_eq!(bad_report.total_locked, 0);
    assert!(bad_lockfile.get(PWR_FLAG_SYMBOL_ID).is_none());
}

#[test]
fn refresh_lockfile_returns_not_found_when_pwr_flag_is_explicitly_requested_and_missing() {
    let circuit = Circuit::new("explicit_req");
    let err = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            requested_symbols: vec![PWR_FLAG_SYMBOL_ID.to_owned()],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect_err("explicit requested_symbols must fail when missing");
    assert!(matches!(
        err,
        CoreError::NotFound {
            kind: "symbol",
            ref target,
        } if target == PWR_FLAG_SYMBOL_ID
    ));
}

#[test]
fn refresh_lockfile_rejects_traversal_symbol_ids_and_malformed_or_deep_libraries() {
    use netloom_core::symbol::sexpr::MAX_SEXPR_DEPTH;

    let dir = TempDir::new().expect("temp dir");
    let kicad_dir = dir.path().join("kicad_libs");
    fs::create_dir_all(&kicad_dir).expect("mkdir");
    // Place a valid library outside kicad_libs so a traversal escape would find it if unguarded.
    fs::write(dir.path().join("escaped.kicad_sym"), AMPLIFIER_OP_FIXTURE)
        .expect("write escaped lib");

    let circuit = Circuit::new("traversal_test");
    let err = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            kicad_lib_dirs: vec![kicad_dir.clone()],
            requested_symbols: vec!["../escaped:TL074".into()],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect_err("traversal symbol_id must fail validation");
    assert!(matches!(err, CoreError::Validation(_)));

    // Truncated .kicad_sym file in local_sym_files fails with Validation instead of panicking.
    let truncated_path = dir.path().join("truncated.kicad_sym");
    fs::write(
        &truncated_path,
        r#"(kicad_symbol_lib (symbol "Broken" (property "Ref")))"#,
    )
    .expect("write truncated lib");
    let err = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            local_sym_files: vec![truncated_path],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect_err("truncated .kicad_sym must fail validation");
    assert!(matches!(err, CoreError::Validation(_)));

    // Overly nested .kicad_sym file fails with Validation instead of overflowing the stack.
    let deep_path = dir.path().join("deep.kicad_sym");
    let deep_input = format!(
        "{}{}",
        "(".repeat(MAX_SEXPR_DEPTH + 2),
        ")".repeat(MAX_SEXPR_DEPTH + 2)
    );
    fs::write(&deep_path, deep_input).expect("write deep lib");
    let err = refresh_lockfile(
        &SymbolLibrary::new(),
        &circuit,
        &SymbolRefreshOptions {
            local_sym_files: vec![deep_path],
            ..SymbolRefreshOptions::default()
        },
    )
    .expect_err("overly nested .kicad_sym must fail validation");
    assert!(matches!(err, CoreError::Validation(_)));
}

#[test]
#[allow(clippy::too_many_lines)]
fn symbol_refresh_skip_malformed_skips_unrelated_and_errors_with_fallback_on_requested() {
    let dir = TempDir::new().expect("temp dir");
    let kicad_dir = dir.path().join("kicad_libs");
    fs::create_dir_all(&kicad_dir).expect("mkdir");
    let vendor_sym = kicad_dir.join("Vendor.kicad_sym");
    fs::write(
        &vendor_sym,
        r#"(kicad_symbol_lib
  (version 20241209)
  (generator "kicad_symbol_editor")
  (symbol "GoodPart"
    (property "Reference" "R" (at 0 0 0))
    (symbol "GoodPart_1_1"
      (pin passive line (at 0 0 0) (length 2.54) (name "1") (number "1"))
    )
  )
  (symbol "BrokenPart"
    (property "Reference")
  )
)"#,
    )
    .expect("write vendor lib");

    // Strict mode (skip_malformed = false) fails.
    let mut symbols = SymbolLibrary::new();
    let mut circuit = Circuit::new("demo");
    let strict_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::SymbolRefresh {
            kicad_lib_dirs: vec![kicad_dir.to_string_lossy().into_owned()],
            local_sym_files: Vec::new(),
            custom_symbols: Vec::new(),
            requested_symbols: vec!["Vendor:GoodPart".into()],
            skip_malformed: false,
        },
        ExecutionMode::Headless,
    );
    assert!(!strict_resp.ok);
    assert_eq!(strict_resp.error.unwrap().code, ErrorCode::Validation);

    // Opt-in skip_malformed = true loads GoodPart and reports BrokenPart diagnostic.
    let partial_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::SymbolRefresh {
            kicad_lib_dirs: vec![kicad_dir.to_string_lossy().into_owned()],
            local_sym_files: Vec::new(),
            custom_symbols: Vec::new(),
            requested_symbols: vec!["Vendor:GoodPart".into()],
            skip_malformed: true,
        },
        ExecutionMode::Headless,
    );
    assert!(
        partial_resp.ok,
        "expected ok response, got: {partial_resp:?}"
    );
    let Some(ResponseData::SymbolRefresh(report)) = partial_resp.data else {
        panic!("expected SymbolRefresh response data");
    };
    assert_eq!(report.refreshed, vec!["Vendor:GoodPart"]);
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.diagnostics[0].symbol_id, "Vendor:BrokenPart");
    assert_eq!(
        report.diagnostics[0].source_file,
        vendor_sym.display().to_string()
    );
    assert!(symbols.get("Vendor:GoodPart").is_some());

    // Requesting BrokenPart itself fails with Validation (and fallback guidance when in existing).
    let custom_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::SymbolRefresh {
            kicad_lib_dirs: vec![kicad_dir.to_string_lossy().into_owned()],
            local_sym_files: Vec::new(),
            custom_symbols: vec![CustomSymbolSpec {
                symbol_id: "Vendor:BrokenPart".into(),
                reference_prefix: "U".into(),
                value: Some("BrokenPart".into()),
                footprint: None,
                datasheet: None,
                description: None,
                units: vec![CustomUnitSpec {
                    unit_number: 1,
                    pins: vec![PinSpec {
                        number: "1".into(),
                        name: "IN".into(),
                        electrical_type: PinElectricalType::Passive,
                    }],
                }],
            }],
            requested_symbols: vec!["Vendor:BrokenPart".into()],
            skip_malformed: true,
        },
        ExecutionMode::Headless,
    );
    assert!(custom_resp.ok, "custom override must succeed without error");
    assert!(symbols.get("Vendor:BrokenPart").is_some());

    // Now BrokenPart is in `symbols` (existing lockfile); refreshing without custom_symbols fails
    // with guidance pointing to the existing Circuit lockfile.
    let err_resp = execute_with_symbols(
        &mut circuit,
        &mut symbols,
        Request::SymbolRefresh {
            kicad_lib_dirs: vec![kicad_dir.to_string_lossy().into_owned()],
            local_sym_files: Vec::new(),
            custom_symbols: Vec::new(),
            requested_symbols: vec!["Vendor:BrokenPart".into()],
            skip_malformed: true,
        },
        ExecutionMode::Headless,
    );
    assert!(!err_resp.ok);
    let err = err_resp.error.unwrap();
    assert_eq!(err.code, ErrorCode::Validation);
    assert!(
        err.message
            .contains("a valid fallback is available in the existing Circuit lockfile"),
        "unexpected error message: {}",
        err.message
    );

    // Strict lockfile loading always rejects a corrupted <circuit>.symbols.kicad_sym.
    let corrupted_lockfile = dir.path().join("demo.symbols.kicad_sym");
    fs::write(
        &corrupted_lockfile,
        r#"(kicad_symbol_lib (symbol "LockedBad" (property "Ref")))"#,
    )
    .expect("write corrupted lockfile");
    let store = netloom_core::persistence::CircuitStore::try_new(dir.path().join("demo")).unwrap();
    assert!(store.load_symbol_library().is_err());
}
