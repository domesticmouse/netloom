//! Deterministic Electrical Rules Check (ERC) engine and ERC Waiver evaluation.
//!
//! Evaluates a layout-free `Circuit` on demand and emits deterministically ordered
//! `ErcDiagnostic`s across connectivity, power drive, pin electrical type compatibility,
//! SMD fabrication metadata, and multi-unit IC unit accounting (per ADR-0002).

use std::collections::BTreeMap;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{
    AssemblyBucket, Circuit, Component, ErcWaiver, Net, Pin, PinElectricalType, PinState,
    PowerRailDrive, Unit,
};

/// Severity of a computed ERC Diagnostic.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ErcSeverity {
    /// Non-fatal engineering advisory (does not fail `netloom check` exit status).
    Warning,
    /// Electrical or fabrication error that fails `netloom check` unless waived.
    Error,
}

impl ErcSeverity {
    /// Returns the canonical `snake_case` label for this severity.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

impl std::fmt::Display for ErcSeverity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical deterministic ERC rule identifier.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ErcRule {
    /// Pin is unconnected (`PinState::Floating`) and not explicitly marked No-Connect.
    FloatingPin,
    /// Power Rail has no `power_out` driver and is not marked `drive: external`.
    UndrivenPowerRail,
    /// Incompatible Pin electrical types share a Net (or a `no_connect` pin is connected to a Net).
    PinElectricalConflict,
    /// SMD Component (`basic_smd` or `extended_smd`) is missing an LCSC part number.
    MissingSmdLcsc,
    /// SMD Component (`basic_smd` or `extended_smd`) is missing a KiCad footprint.
    MissingSmdFootprint,
    /// Unit of a multi-unit Component is unassigned to a Block or has no connected Pins.
    UnusedMultiUnit,
}

impl ErcRule {
    /// Returns the canonical `snake_case` rule identifier used in diagnostics and `ErcWaiver`s.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FloatingPin => "floating_pin",
            Self::UndrivenPowerRail => "undriven_power_rail",
            Self::PinElectricalConflict => "pin_electrical_conflict",
            Self::MissingSmdLcsc => "missing_smd_lcsc",
            Self::MissingSmdFootprint => "missing_smd_footprint",
            Self::UnusedMultiUnit => "unused_multi_unit",
        }
    }

    /// Parses a canonical `snake_case` ERC rule identifier.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "floating_pin" => Some(Self::FloatingPin),
            "undriven_power_rail" => Some(Self::UndrivenPowerRail),
            "pin_electrical_conflict" => Some(Self::PinElectricalConflict),
            "missing_smd_lcsc" => Some(Self::MissingSmdLcsc),
            "missing_smd_footprint" => Some(Self::MissingSmdFootprint),
            "unused_multi_unit" => Some(Self::UnusedMultiUnit),
            _ => None,
        }
    }
}

/// Error returned when parsing an unrecognized [`ErcRule`] identifier.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown ERC rule '{input}'")]
pub struct ParseErcRuleError {
    input: String,
}

impl FromStr for ErcRule {
    type Err = ParseErcRuleError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| ParseErcRuleError {
            input: s.to_owned(),
        })
    }
}

impl std::fmt::Display for ErcRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single computed ERC finding derived on demand from a `Circuit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErcDiagnostic {
    /// Rule that produced this diagnostic.
    pub rule: ErcRule,
    /// Diagnostic severity (`error` or `warning`).
    pub severity: ErcSeverity,
    /// Canonical target address (e.g., `U1.3`, `+12V`, `BUS:U1.1,U2.1`, `C1`, `U1.2`).
    pub target: String,
    /// Human- and agent-readable explanation of the finding.
    pub message: String,
    /// `true` when excused by a persisted `ErcWaiver`.
    pub waived: bool,
    /// Identifier (`wvr_...`) of the matching `ErcWaiver`, when waived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiver_id: Option<String>,
    /// Rationale recorded on the matching `ErcWaiver`, when waived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiver_rationale: Option<String>,
}

/// Deterministic ERC report returned by [`run_erc`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErcReport {
    /// `true` when `error_count == 0` (all errors resolved or explicitly waived).
    pub passed: bool,
    /// Count of unwaived errors.
    pub error_count: usize,
    /// Count of unwaived warnings.
    pub warning_count: usize,
    /// Count of diagnostics excused by persisted `ErcWaiver`s.
    pub waived_count: usize,
    /// All computed diagnostics (including waived ones for auditability), deterministically ordered.
    pub diagnostics: Vec<ErcDiagnostic>,
}

#[derive(Debug, Clone)]
struct ConnectedPinRef<'a> {
    comp_id: &'a str,
    refdes: &'a str,
    pin_number: &'a str,
    pin_name: &'a str,
    electrical_type: PinElectricalType,
}

/// Evaluates all deterministic ERC rules against `circuit`, applying any persisted `ErcWaiver`s.
pub fn run_erc(circuit: &Circuit) -> ErcReport {
    let mut diagnostics = Vec::new();

    // Index all pins connected to each Net (sorted deterministically by refdes, pin_number).
    let mut pins_by_net: BTreeMap<&str, Vec<ConnectedPinRef<'_>>> = BTreeMap::new();
    for comp in &circuit.components {
        for unit in &comp.units {
            for pin in &unit.pins {
                if let PinState::Connected { net } = &pin.state {
                    pins_by_net
                        .entry(net.as_str())
                        .or_default()
                        .push(ConnectedPinRef {
                            comp_id: comp.id.as_str(),
                            refdes: comp.refdes.as_str(),
                            pin_number: pin.number.as_str(),
                            pin_name: pin.name.as_str(),
                            electrical_type: pin.electrical_type,
                        });
                }
            }
        }
    }
    for pins in pins_by_net.values_mut() {
        pins.sort_by(|a, b| (a.refdes, a.pin_number).cmp(&(b.refdes, b.pin_number)));
    }

    check_components(circuit, &mut diagnostics);
    check_nets(circuit, &pins_by_net, &mut diagnostics);

    diagnostics.sort_by(|a, b| {
        (a.rule, a.target.as_str(), a.message.as_str()).cmp(&(
            b.rule,
            b.target.as_str(),
            b.message.as_str(),
        ))
    });

    let mut error_count = 0;
    let mut warning_count = 0;
    let mut waived_count = 0;

    for diag in &diagnostics {
        if diag.waived {
            waived_count += 1;
        } else {
            match diag.severity {
                ErcSeverity::Error => error_count += 1,
                ErcSeverity::Warning => warning_count += 1,
            }
        }
    }

    ErcReport {
        passed: error_count == 0,
        error_count,
        warning_count,
        waived_count,
        diagnostics,
    }
}

fn check_components(circuit: &Circuit, diagnostics: &mut Vec<ErcDiagnostic>) {
    for comp in &circuit.components {
        check_smd_metadata(circuit, comp, diagnostics);

        let is_multi_unit = comp.units.len() > 1;
        for unit in &comp.units {
            if is_multi_unit {
                check_multi_unit(circuit, comp, unit, diagnostics);
            }
            for pin in &unit.pins {
                check_floating_pin(circuit, comp, pin, diagnostics);
            }
        }
    }
}

fn check_smd_metadata(circuit: &Circuit, comp: &Component, diagnostics: &mut Vec<ErcDiagnostic>) {
    if !matches!(
        comp.assembly_bucket,
        AssemblyBucket::BasicSmd | AssemblyBucket::ExtendedSmd
    ) {
        return;
    }

    let aliases = [comp.id.as_str()];

    if comp
        .sourcing
        .lcsc
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        push_diagnostic(
            &circuit.erc_waivers,
            diagnostics,
            ErcRule::MissingSmdLcsc,
            ErcSeverity::Error,
            comp.refdes.clone(),
            format!(
                "SMD Component {} ({}) is missing sourcing.lcsc",
                comp.refdes,
                comp.assembly_bucket.as_str()
            ),
            &aliases,
        );
    }

    if comp
        .footprint
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        push_diagnostic(
            &circuit.erc_waivers,
            diagnostics,
            ErcRule::MissingSmdFootprint,
            ErcSeverity::Error,
            comp.refdes.clone(),
            format!(
                "SMD Component {} ({}) is missing footprint",
                comp.refdes,
                comp.assembly_bucket.as_str()
            ),
            &aliases,
        );
    }
}

fn check_multi_unit(
    circuit: &Circuit,
    comp: &Component,
    unit: &Unit,
    diagnostics: &mut Vec<ErcDiagnostic>,
) {
    let unassigned = unit.block.is_none();
    let unused = !unit.pins.is_empty()
        && unit
            .pins
            .iter()
            .all(|p| !matches!(p.state, PinState::Connected { .. }));

    if !unassigned && !unused {
        return;
    }

    let reason = match (unassigned, unused) {
        (true, true) => "unassigned to any Block and has no connected Pins",
        (true, false) => "unassigned to any Block",
        (false, true) => "has no connected Pins",
        (false, false) => unreachable!(),
    };

    let target = format!("{}.{}", comp.refdes, unit.unit_number);
    let comp_id_addr = format!("{}.{}", comp.id, unit.unit_number);
    let aliases = [comp_id_addr.as_str(), unit.id.as_str()];

    push_diagnostic(
        &circuit.erc_waivers,
        diagnostics,
        ErcRule::UnusedMultiUnit,
        ErcSeverity::Error,
        target,
        format!(
            "Unit {}.{} of multi-unit Component {} is {reason}",
            comp.refdes, unit.unit_number, comp.refdes
        ),
        &aliases,
    );
}

fn check_floating_pin(
    circuit: &Circuit,
    comp: &Component,
    pin: &Pin,
    diagnostics: &mut Vec<ErcDiagnostic>,
) {
    if pin.electrical_type == PinElectricalType::NoConnect {
        return;
    }
    if !matches!(pin.state, PinState::Floating) {
        return;
    }

    let target = format!("{}.{}", comp.refdes, pin.number);
    let comp_id_addr = format!("{}.{}", comp.id, pin.number);
    let aliases = [comp_id_addr.as_str()];

    push_diagnostic(
        &circuit.erc_waivers,
        diagnostics,
        ErcRule::FloatingPin,
        ErcSeverity::Error,
        target,
        format!(
            "Pin {}.{} ({}) is floating; connect to a Net or mark No-Connect",
            comp.refdes, pin.number, pin.name
        ),
        &aliases,
    );
}

fn check_nets(
    circuit: &Circuit,
    pins_by_net: &BTreeMap<&str, Vec<ConnectedPinRef<'_>>>,
    diagnostics: &mut Vec<ErcDiagnostic>,
) {
    for net in &circuit.nets {
        let connected = pins_by_net
            .get(net.name.as_str())
            .map_or(&[][..], Vec::as_slice);

        check_power_rail_drive(circuit, net, connected, diagnostics);
        check_net_pin_conflicts(circuit, net, connected, diagnostics);
    }
}

fn check_power_rail_drive(
    circuit: &Circuit,
    net: &Net,
    connected: &[ConnectedPinRef<'_>],
    diagnostics: &mut Vec<ErcDiagnostic>,
) {
    let Some(power_rail) = net.power_rail else {
        return;
    };
    if power_rail.drive == PowerRailDrive::External {
        return;
    }
    let has_power_out = connected
        .iter()
        .any(|p| p.electrical_type == PinElectricalType::PowerOut);
    if has_power_out {
        return;
    }

    let aliases = [net.id.as_str()];
    push_diagnostic(
        &circuit.erc_waivers,
        diagnostics,
        ErcRule::UndrivenPowerRail,
        ErcSeverity::Error,
        net.name.clone(),
        format!(
            "Power Rail '{}' has no power_out driver and is not marked drive: external",
            net.name
        ),
        &aliases,
    );
}

fn check_net_pin_conflicts(
    circuit: &Circuit,
    net: &Net,
    connected: &[ConnectedPinRef<'_>],
    diagnostics: &mut Vec<ErcDiagnostic>,
) {
    for pin in connected {
        if pin.electrical_type == PinElectricalType::NoConnect {
            let pin_addr = format!("{}.{}", pin.refdes, pin.pin_number);
            let comp_id_pin = format!("{}.{}", pin.comp_id, pin.pin_number);
            let target = format!("{}:{pin_addr}", net.name);
            let aliases = [
                pin_addr.as_str(),
                comp_id_pin.as_str(),
                net.name.as_str(),
                net.id.as_str(),
            ];
            push_diagnostic(
                &circuit.erc_waivers,
                diagnostics,
                ErcRule::PinElectricalConflict,
                ErcSeverity::Error,
                target,
                format!(
                    "Pin {pin_addr} ({}) has electrical type no_connect but is connected to Net '{}'",
                    pin.pin_name, net.name
                ),
                &aliases,
            );
        }
    }

    for (i, a) in connected.iter().enumerate() {
        for b in &connected[i + 1..] {
            if let Some(severity) = pin_pair_conflict(a.electrical_type, b.electrical_type) {
                let target = format!(
                    "{}:{}.{},{}.{}",
                    net.name, a.refdes, a.pin_number, b.refdes, b.pin_number
                );
                let aliases = [net.name.as_str(), net.id.as_str()];
                push_diagnostic(
                    &circuit.erc_waivers,
                    diagnostics,
                    ErcRule::PinElectricalConflict,
                    severity,
                    target,
                    format!(
                        "Pin electrical conflict on Net '{}': {}.{} ({}) vs {}.{} ({})",
                        net.name,
                        a.refdes,
                        a.pin_number,
                        a.electrical_type.as_str(),
                        b.refdes,
                        b.pin_number,
                        b.electrical_type.as_str(),
                    ),
                    &aliases,
                );
            }
        }
    }
}

const fn pin_pair_conflict(a: PinElectricalType, b: PinElectricalType) -> Option<ErcSeverity> {
    use PinElectricalType::{
        Bidirectional, OpenCollector, OpenEmitter, Output, PowerOut, TriState,
    };

    match (a, b) {
        (Output | PowerOut, Output | PowerOut) => Some(ErcSeverity::Error),
        (Output, OpenCollector | OpenEmitter | TriState)
        | (OpenCollector | OpenEmitter | TriState, Output)
        | (PowerOut, Bidirectional | OpenCollector | OpenEmitter | TriState)
        | (Bidirectional | OpenCollector | OpenEmitter | TriState, PowerOut)
        | (OpenCollector, OpenEmitter)
        | (OpenEmitter, OpenCollector) => Some(ErcSeverity::Warning),
        _ => None,
    }
}

fn push_diagnostic(
    waivers: &[ErcWaiver],
    diagnostics: &mut Vec<ErcDiagnostic>,
    rule: ErcRule,
    severity: ErcSeverity,
    target: String,
    message: String,
    extra_aliases: &[&str],
) {
    let matched = find_matching_waiver(waivers, rule, target.as_str(), extra_aliases);
    diagnostics.push(ErcDiagnostic {
        rule,
        severity,
        target,
        message,
        waived: matched.is_some(),
        waiver_id: matched.map(|w| w.id.clone()),
        waiver_rationale: matched.map(|w| w.rationale.clone()),
    });
}

fn find_matching_waiver<'a>(
    waivers: &'a [ErcWaiver],
    rule: ErcRule,
    canonical_target: &str,
    extra_aliases: &[&str],
) -> Option<&'a ErcWaiver> {
    let rule_str = rule.as_str();
    waivers.iter().find(|w| {
        w.rule == rule_str
            && (w.target == canonical_target
                || extra_aliases.iter().any(|alias| w.target == *alias))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Component, Pin, PinElectricalType, PinState, Sourcing, Unit};

    #[test]
    fn erc_severity_and_rule_parse_cover_all_variants() {
        assert_eq!(ErcSeverity::Warning.as_str(), "warning");
        assert_eq!(ErcSeverity::Error.as_str(), "error");

        let all = [
            ("floating_pin", ErcRule::FloatingPin),
            ("undriven_power_rail", ErcRule::UndrivenPowerRail),
            ("pin_electrical_conflict", ErcRule::PinElectricalConflict),
            ("missing_smd_lcsc", ErcRule::MissingSmdLcsc),
            ("missing_smd_footprint", ErcRule::MissingSmdFootprint),
            ("unused_multi_unit", ErcRule::UnusedMultiUnit),
        ];
        for (raw, expected) in all {
            assert_eq!(ErcRule::parse(raw), Some(expected));
            assert_eq!(expected.as_str(), raw);
        }
        assert_eq!(ErcRule::parse("unknown_rule"), None);
    }

    #[test]
    fn single_unit_component_without_block_or_nets_does_not_emit_unused_multi_unit() {
        let mut circuit = Circuit::new("single-unit-erc");
        circuit.components.push(Component {
            id: "comp_1".into(),
            refdes: "R1".into(),
            symbol_id: "Device:R".into(),
            value: "10k".into(),
            footprint: Some("Resistor_SMD:R_0603".into()),
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![Unit {
                id: "unit_1".into(),
                unit_number: 1,
                name: None,
                block: None,
                pins: vec![Pin {
                    number: "1".into(),
                    name: "~".into(),
                    electrical_type: PinElectricalType::Passive,
                    state: PinState::NoConnect,
                }],
            }],
        });

        let report = run_erc(&circuit);
        assert!(
            report
                .diagnostics
                .iter()
                .all(|d| d.rule != ErcRule::UnusedMultiUnit),
            "single-unit component must not emit UnusedMultiUnit: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn find_matching_waiver_requires_rule_and_exact_target_or_alias() {
        let waiver = ErcWaiver {
            id: "w1".into(),
            rule: "floating_pin".into(),
            target: "U1.2".into(),
            rationale: "unused".into(),
            author: Some("test".into()),
        };
        let waivers = [waiver];

        // Exact canonical target match
        assert!(find_matching_waiver(&waivers, ErcRule::FloatingPin, "U1.2", &[]).is_some());
        // Exact alias match
        assert!(
            find_matching_waiver(&waivers, ErcRule::FloatingPin, "comp_1.2", &["U1.2"]).is_some()
        );
        // Same rule, neither canonical target nor alias matches
        assert!(
            find_matching_waiver(&waivers, ErcRule::FloatingPin, "U1.3", &["comp_1.3"]).is_none()
        );
        // Different rule, same target must not match
        assert!(find_matching_waiver(&waivers, ErcRule::UndrivenPowerRail, "U1.2", &[]).is_none());
    }
}
