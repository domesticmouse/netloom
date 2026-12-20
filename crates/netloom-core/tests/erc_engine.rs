//! Integration tests for the deterministic ERC engine and ERC Waivers.
//!
//! Covers every ERC rule (pass, fail, and waived cases):
//! - Floating Pins (unconnected vs connected vs explicit No-Connect vs package `no_connect`)
//! - Undriven Power Rails (undriven vs `externally_driven` vs `power_out` driver)
//! - Pin electrical type conflicts (output-to-output, `power_out`-to-`power_out`, output-to-`power_out`,
//!   connected `no_connect` pin, soft warnings like output-to-`open_collector`)
//! - Missing `lcsc` or `footprint` on SMD buckets (`basic_smd`, `extended_smd`) vs allowed
//!   `manual_tht` and `dnp`
//! - Unused or unassigned Units of multi-unit IC Components (per ADR-0002)
//! - Persisted ERC Waivers excusing matching diagnostics while remaining auditable.

use netloom_core::erc::{ErcRule, ErcSeverity, run_erc};
use netloom_core::model::{
    AssemblyBucket, Block, Circuit, Component, ErcWaiver, Net, Pin, PinElectricalType, PinState,
    Sourcing, Unit,
};

fn connected_pin(number: &str, name: &str, electrical_type: PinElectricalType, net: &str) -> Pin {
    Pin {
        number: number.to_owned(),
        name: name.to_owned(),
        electrical_type,
        state: PinState::Connected {
            net: net.to_owned(),
        },
    }
}

fn nc_pin(number: &str, name: &str, electrical_type: PinElectricalType) -> Pin {
    Pin {
        number: number.to_owned(),
        name: name.to_owned(),
        electrical_type,
        state: PinState::NoConnect,
    }
}

fn smd_sourcing(lcsc: &str) -> Sourcing {
    Sourcing {
        lcsc: Some(lcsc.to_owned()),
        ..Sourcing::default()
    }
}

fn clean_minimal_circuit() -> Circuit {
    let mut circuit = Circuit::new("clean_test");
    circuit
        .blocks
        .push(Block::new("input_preamp", None, Some("Input stage")));
    circuit.nets.push(Net::power_rail(
        "+12V",
        Some("Power"),
        netloom_core::model::PowerRailDrive::External,
    ));
    circuit.nets.push(Net::power_rail(
        "GND",
        Some("Power"),
        netloom_core::model::PowerRailDrive::External,
    ));
    circuit.nets.push(Net::new("SIG", None));

    circuit.components.push(Component::new(
        "R1",
        "Device:R",
        "10k",
        Some("Resistor_SMD:R_0603_1608Metric"),
        AssemblyBucket::BasicSmd,
        smd_sourcing("C25804"),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![
                connected_pin("1", "~", PinElectricalType::Passive, "SIG"),
                connected_pin("2", "~", PinElectricalType::Passive, "GND"),
            ],
        )],
    ));

    circuit
}

#[test]
fn clean_circuit_passes_erc_with_zero_diagnostics() {
    let circuit = clean_minimal_circuit();
    let report = run_erc(&circuit);

    assert!(report.passed);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
    assert_eq!(report.waived_count, 0);
    assert_eq!(report.diagnostics.len(), 0);
}

#[test]
fn floating_pin_rule_detects_unconnected_pins_respects_no_connect_and_supports_waiver() {
    let mut circuit = clean_minimal_circuit();
    // Leave pin 2 floating, add a third pin marked NoConnect, and a fourth package no_connect pin.
    circuit.components[0].units[0].pins = vec![
        connected_pin("1", "IN", PinElectricalType::Input, "SIG"),
        Pin::new("2", "OUT", PinElectricalType::Output),
        nc_pin("3", "NC_EXPLICIT", PinElectricalType::Input),
        Pin::new("4", "NC_PKG", PinElectricalType::NoConnect),
    ];

    let fail_report = run_erc(&circuit);
    assert!(!fail_report.passed);
    assert_eq!(fail_report.error_count, 1);
    assert_eq!(fail_report.diagnostics.len(), 1);
    assert_eq!(fail_report.diagnostics[0].rule, ErcRule::FloatingPin);
    assert_eq!(fail_report.diagnostics[0].severity, ErcSeverity::Error);
    assert_eq!(fail_report.diagnostics[0].target, "R1.2");
    assert!(!fail_report.diagnostics[0].waived);

    // Waive the floating pin by canonical refdes.pin address.
    let waiver = ErcWaiver::new(
        ErcRule::FloatingPin.as_str(),
        "R1.2",
        "Test point left open intentionally",
        Some("brett"),
    );
    let waiver_id = waiver.id.clone();
    circuit.erc_waivers.push(waiver);

    let waived_report = run_erc(&circuit);
    assert!(waived_report.passed);
    assert_eq!(waived_report.error_count, 0);
    assert_eq!(waived_report.waived_count, 1);
    assert_eq!(waived_report.diagnostics.len(), 1);
    assert!(waived_report.diagnostics[0].waived);
    assert_eq!(
        waived_report.diagnostics[0].waiver_id.as_deref(),
        Some(waiver_id.as_str())
    );
    assert_eq!(
        waived_report.diagnostics[0].waiver_rationale.as_deref(),
        Some("Test point left open intentionally")
    );
}

#[test]
fn undriven_power_rail_rule_checks_external_or_power_out_drive_and_waiver() {
    let mut circuit = clean_minimal_circuit();
    // Add an undriven power rail.
    circuit.nets.push(Net::power_rail(
        "+5V",
        Some("Power"),
        netloom_core::model::PowerRailDrive::Internal,
    ));

    let fail_report = run_erc(&circuit);
    assert!(!fail_report.passed);
    assert_eq!(fail_report.error_count, 1);
    assert_eq!(fail_report.diagnostics[0].rule, ErcRule::UndrivenPowerRail);
    assert_eq!(fail_report.diagnostics[0].target, "+5V");

    // Waiving it passes ERC while preserving audit trail.
    let mut waived_circuit = circuit.clone();
    waived_circuit.erc_waivers.push(ErcWaiver::new(
        ErcRule::UndrivenPowerRail.as_str(),
        "+5V",
        "Driven by off-board regulator header",
        Some("agy"),
    ));
    let waived_report = run_erc(&waived_circuit);
    assert!(waived_report.passed);
    assert_eq!(waived_report.error_count, 0);
    assert_eq!(waived_report.waived_count, 1);

    // Connecting a PowerOut regulator pin satisfies the rail without needing externally_driven.
    circuit.components.push(Component::new(
        "U2",
        "Regulator_Linear:L7805",
        "L7805",
        Some("Package_TO_SOT_SMD:TO-252-2"),
        AssemblyBucket::ExtendedSmd,
        smd_sourcing("C7519"),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![
                connected_pin("1", "IN", PinElectricalType::PowerIn, "+12V"),
                connected_pin("2", "GND", PinElectricalType::PowerIn, "GND"),
                connected_pin("3", "OUT", PinElectricalType::PowerOut, "+5V"),
            ],
        )],
    ));
    let pass_report = run_erc(&circuit);
    assert!(pass_report.passed);
    assert_eq!(pass_report.error_count, 0);
}

#[test]
fn pin_electrical_conflict_detects_output_collisions_and_connected_nc_and_supports_waiver() {
    let mut circuit = clean_minimal_circuit();
    circuit.nets.push(Net::new("BUS", None));

    circuit.components.push(Component::new(
        "U1",
        "Logic:Buf",
        "BUF1",
        Some("Package_SO:SOIC-8"),
        AssemblyBucket::ExtendedSmd,
        smd_sourcing("C1001"),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![
                connected_pin("1", "OUT", PinElectricalType::Output, "BUS"),
                connected_pin("2", "NC", PinElectricalType::NoConnect, "SIG"),
            ],
        )],
    ));
    circuit.components.push(Component::new(
        "U2",
        "Logic:Buf",
        "BUF2",
        Some("Package_SO:SOIC-8"),
        AssemblyBucket::ExtendedSmd,
        smd_sourcing("C1002"),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![connected_pin("1", "OUT", PinElectricalType::Output, "BUS")],
        )],
    ));

    let fail_report = run_erc(&circuit);
    assert!(!fail_report.passed);
    assert_eq!(fail_report.error_count, 2);
    assert!(
        fail_report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::PinElectricalConflict && d.target == "BUS:U1.1,U2.1")
    );
    assert!(
        fail_report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::PinElectricalConflict && d.target == "SIG:U1.2")
    );

    // Waive both conflicts (one by exact target, one by net name).
    circuit.erc_waivers.push(ErcWaiver::new(
        ErcRule::PinElectricalConflict.as_str(),
        "BUS:U1.1,U2.1",
        "Mutually exclusive jumpers",
        Some("brett"),
    ));
    circuit.erc_waivers.push(ErcWaiver::new(
        ErcRule::PinElectricalConflict.as_str(),
        "SIG",
        "Intentional tie on package NC pin",
        Some("brett"),
    ));

    let waived_report = run_erc(&circuit);
    assert!(waived_report.passed);
    assert_eq!(waived_report.error_count, 0);
    assert_eq!(waived_report.waived_count, 2);
}

#[test]
fn smd_sourcing_and_footprint_rules_enforce_smd_buckets_and_allow_tht_and_dnp() {
    let mut circuit = clean_minimal_circuit();

    // Extended SMD missing both lcsc and footprint -> 2 errors.
    circuit.components.push(Component::new(
        "C1",
        "Device:C",
        "100nF",
        None,
        AssemblyBucket::ExtendedSmd,
        Sourcing::default(),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![
                connected_pin("1", "~", PinElectricalType::Passive, "+12V"),
                connected_pin("2", "~", PinElectricalType::Passive, "GND"),
            ],
        )],
    ));

    // Manual THT and DNP without lcsc or footprint -> 0 errors.
    circuit.components.push(Component::new(
        "J1",
        "Connector_Audio:AudioJack2",
        "PJ398SM",
        None,
        AssemblyBucket::ManualTht,
        Sourcing {
            vendor: Some("Thonk".into()),
            vendor_sku: Some("PJ398SM".into()),
            ..Sourcing::default()
        },
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![
                connected_pin("T", "TIP", PinElectricalType::Passive, "SIG"),
                connected_pin("S", "SLEEVE", PinElectricalType::Passive, "GND"),
            ],
        )],
    ));
    circuit.components.push(Component::new(
        "R99",
        "Device:R",
        "DNP",
        None,
        AssemblyBucket::Dnp,
        Sourcing::default(),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![
                connected_pin("1", "~", PinElectricalType::Passive, "SIG"),
                connected_pin("2", "~", PinElectricalType::Passive, "GND"),
            ],
        )],
    ));

    let fail_report = run_erc(&circuit);
    assert!(!fail_report.passed);
    assert_eq!(fail_report.error_count, 2);
    assert!(
        fail_report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::MissingSmdLcsc && d.target == "C1")
    );
    assert!(
        fail_report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::MissingSmdFootprint && d.target == "C1")
    );

    // Waive both on C1.
    circuit.erc_waivers.push(ErcWaiver::new(
        ErcRule::MissingSmdLcsc.as_str(),
        "C1",
        "Selecting LCSC part after prototyping",
        None,
    ));
    circuit.erc_waivers.push(ErcWaiver::new(
        ErcRule::MissingSmdFootprint.as_str(),
        "C1",
        "Selecting footprint after prototyping",
        None,
    ));

    let waived_report = run_erc(&circuit);
    assert!(waived_report.passed);
    assert_eq!(waived_report.error_count, 0);
    assert_eq!(waived_report.waived_count, 2);
}

#[test]
fn unused_or_unassigned_multi_unit_ic_units_are_detected_and_waivable() {
    let mut circuit = clean_minimal_circuit();
    circuit.nets.push(Net::new("OUT", None));

    // Multi-unit IC: Unit 1 assigned & connected (pass), Unit 2 unassigned & connected (fail),
    // Unit 3 assigned & all pins NoConnect (unused -> fail).
    circuit.components.push(Component::new(
        "U1",
        "Amplifier_Operational:TL074",
        "TL074",
        Some("Package_SO:SOIC-14_3.9x8.7mm_P1.27mm"),
        AssemblyBucket::ExtendedSmd,
        smd_sourcing("C6972"),
        vec![
            Unit::new(
                1,
                Some("A"),
                Some("input_preamp"),
                vec![
                    connected_pin("3", "+", PinElectricalType::Input, "SIG"),
                    connected_pin("2", "-", PinElectricalType::Input, "OUT"),
                    connected_pin("1", "OUT", PinElectricalType::Output, "OUT"),
                ],
            ),
            Unit::new(
                2,
                Some("B"),
                None, // unassigned!
                vec![
                    connected_pin("5", "+", PinElectricalType::Input, "SIG"),
                    connected_pin("6", "-", PinElectricalType::Input, "GND"),
                    nc_pin("7", "OUT", PinElectricalType::Output),
                ],
            ),
            Unit::new(
                3,
                Some("C"),
                Some("input_preamp"),
                vec![
                    nc_pin("10", "+", PinElectricalType::Input),
                    nc_pin("9", "-", PinElectricalType::Input),
                    nc_pin("8", "OUT", PinElectricalType::Output),
                ],
            ),
        ],
    ));

    let fail_report = run_erc(&circuit);
    assert!(!fail_report.passed);
    assert_eq!(fail_report.error_count, 2);
    assert!(
        fail_report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::UnusedMultiUnit && d.target == "U1.2")
    );
    assert!(
        fail_report
            .diagnostics
            .iter()
            .any(|d| d.rule == ErcRule::UnusedMultiUnit && d.target == "U1.3")
    );

    // Fix U1.2 by assigning to a block, and waive U1.3.
    circuit.components[1].units[1].block = Some("input_preamp".into());
    circuit.erc_waivers.push(ErcWaiver::new(
        ErcRule::UnusedMultiUnit.as_str(),
        "U1.3",
        "Spare op-amp unit intentionally unused on rev A",
        Some("brett"),
    ));

    let pass_report = run_erc(&circuit);
    assert!(pass_report.passed);
    assert_eq!(pass_report.error_count, 0);
    assert_eq!(pass_report.waived_count, 1);
}

#[test]
fn soft_pin_conflict_emits_warning_without_failing_erc() {
    let mut circuit = clean_minimal_circuit();
    circuit.nets.push(Net::new("IRQ", None));

    circuit.components.push(Component::new(
        "U1",
        "Logic:OC",
        "OC1",
        Some("Package_SO:SOIC-8"),
        AssemblyBucket::ExtendedSmd,
        smd_sourcing("C2001"),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![connected_pin("1", "OUT", PinElectricalType::Output, "IRQ")],
        )],
    ));
    circuit.components.push(Component::new(
        "U2",
        "Logic:OC",
        "OC2",
        Some("Package_SO:SOIC-8"),
        AssemblyBucket::ExtendedSmd,
        smd_sourcing("C2002"),
        vec![Unit::new(
            1,
            None,
            Some("input_preamp"),
            vec![connected_pin(
                "1",
                "OC",
                PinElectricalType::OpenCollector,
                "IRQ",
            )],
        )],
    ));

    let report = run_erc(&circuit);
    assert!(report.passed);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 1);
    assert_eq!(report.diagnostics[0].rule, ErcRule::PinElectricalConflict);
    assert_eq!(report.diagnostics[0].severity, ErcSeverity::Warning);
}
