//! Dual UUID-or-name target resolution for `viewport_focus` and `viewport_highlight`.

use std::collections::HashSet;

use crate::error::CoreError;
use crate::model::Circuit;
use crate::protocol::{ResolvedViewportTarget, ViewportTargetKind};

/// Resolves a single `viewport_focus` target (Component, Unit, Block, or Net) by UUID or name.
///
/// Supported forms:
/// - Component UUID (`cmp_...`) or reference designator (e.g. `"U1"`, `"R1"`)
/// - Unit UUID (`unt_...`) or `<refdes_or_cmp_id>.<unit_number>` (e.g. `"U1.1"`)
/// - Block UUID (`blk_...`) or Block name (e.g. `"input_preamp"`)
/// - Net UUID (`net_...`) or Net name (e.g. `"PRE"`, `"+12V"`, `"GND"`)
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if `raw` is empty or [`CoreError::NotFound`] if no matching
/// Component, Unit, Block, or Net exists in `circuit`.
pub fn resolve_focus_target(
    circuit: &Circuit,
    raw: &str,
) -> Result<ResolvedViewportTarget, CoreError> {
    resolve_viewport_target(circuit, raw, true)
}

/// Resolves a single `viewport_highlight` target (Component, Unit, or Net) by UUID or name.
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if `raw` is empty or addresses a Block (since
/// `viewport_highlight` targets Components, Units, and Nets), or [`CoreError::NotFound`] if no
/// matching entity exists in `circuit`.
pub fn resolve_highlight_target(
    circuit: &Circuit,
    raw: &str,
) -> Result<ResolvedViewportTarget, CoreError> {
    resolve_viewport_target(circuit, raw, false)
}

/// Resolves and deduplicates an ordered list of `viewport_highlight` targets (preserving order).
///
/// # Errors
///
/// Returns [`CoreError::Validation`] or [`CoreError::NotFound`] if any entry in `raw_targets`
/// fails [`resolve_highlight_target`].
pub fn resolve_highlight_targets(
    circuit: &Circuit,
    raw_targets: &[impl AsRef<str>],
) -> Result<Vec<ResolvedViewportTarget>, CoreError> {
    let mut resolved = Vec::with_capacity(raw_targets.len());
    let mut seen = HashSet::with_capacity(raw_targets.len());
    for raw in raw_targets {
        let target = resolve_highlight_target(circuit, raw.as_ref())?;
        let key = (target.kind, target.id.clone());
        if seen.insert(key) {
            resolved.push(target);
        }
    }
    Ok(resolved)
}

fn resolve_viewport_target(
    circuit: &Circuit,
    raw: &str,
    allow_block: bool,
) -> Result<ResolvedViewportTarget, CoreError> {
    let target = raw.trim();
    if target.is_empty() {
        return Err(CoreError::Validation(
            "viewport target cannot be empty".to_owned(),
        ));
    }

    // 1. Exact UUID matches (prefixes `cmp_`, `unt_`, `blk_`, `net_` are disjoint).
    if let Some(comp) = circuit.components.iter().find(|c| c.id == target) {
        return Ok(ResolvedViewportTarget {
            kind: ViewportTargetKind::Component,
            id: comp.id.clone(),
            label: comp.refdes.clone(),
        });
    }
    for comp in &circuit.components {
        if let Some(unit) = comp.units.iter().find(|u| u.id == target) {
            return Ok(ResolvedViewportTarget {
                kind: ViewportTargetKind::Unit,
                id: unit.id.clone(),
                label: format!("{}.{}", comp.refdes, unit.unit_number),
            });
        }
    }
    if let Some(block) = circuit.blocks.iter().find(|b| b.id == target) {
        if allow_block {
            return Ok(ResolvedViewportTarget {
                kind: ViewportTargetKind::Block,
                id: block.id.clone(),
                label: block.name.clone(),
            });
        }
        return Err(CoreError::Validation(format!(
            "viewport_highlight supports Components, Units, and Nets (not Block '{}')",
            block.name
        )));
    }
    if let Some(net) = circuit.nets.iter().find(|n| n.id == target) {
        return Ok(ResolvedViewportTarget {
            kind: ViewportTargetKind::Net,
            id: net.id.clone(),
            label: net.name.clone(),
        });
    }

    // 2. Unit address `<refdes_or_cmp_id>.<unit_number>`.
    if let Some((comp_ref, unit_str)) = target.rsplit_once('.')
        && let Ok(unit_num) = unit_str.parse::<u32>()
        && let Some(comp) = circuit
            .components
            .iter()
            .find(|c| c.id == comp_ref || c.refdes == comp_ref)
        && let Some(unit) = comp.units.iter().find(|u| u.unit_number == unit_num)
    {
        return Ok(ResolvedViewportTarget {
            kind: ViewportTargetKind::Unit,
            id: unit.id.clone(),
            label: format!("{}.{}", comp.refdes, unit.unit_number),
        });
    }

    // 3. Name / refdes matches.
    if let Some(comp) = circuit.components.iter().find(|c| c.refdes == target) {
        return Ok(ResolvedViewportTarget {
            kind: ViewportTargetKind::Component,
            id: comp.id.clone(),
            label: comp.refdes.clone(),
        });
    }
    if let Some(block) = circuit.blocks.iter().find(|b| b.name == target) {
        if allow_block {
            return Ok(ResolvedViewportTarget {
                kind: ViewportTargetKind::Block,
                id: block.id.clone(),
                label: block.name.clone(),
            });
        }
        return Err(CoreError::Validation(format!(
            "viewport_highlight supports Components, Units, and Nets (not Block '{}')",
            block.name
        )));
    }
    if let Some(net) = circuit.nets.iter().find(|n| n.name == target) {
        return Ok(ResolvedViewportTarget {
            kind: ViewportTargetKind::Net,
            id: net.id.clone(),
            label: net.name.clone(),
        });
    }

    Err(CoreError::NotFound {
        kind: "viewport_target",
        target: target.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::execute;
    use crate::model::{AssemblyBucket, PinElectricalType, Sourcing};
    use crate::protocol::{BatchOp, ExecutionMode, PinSpec, Request, UnitSpec};

    fn sample_circuit() -> Circuit {
        let mut circuit = Circuit::new("viewport_test");
        let resp = execute(
            &mut circuit,
            Request::Batch {
                expected_revision: None,
                ops: vec![
                    BatchOp::AddBlock {
                        name: "input_preamp".to_owned(),
                        parent_block: None,
                        description: None,
                    },
                    BatchOp::AddComponent {
                        refdes: "U1".to_owned(),
                        symbol_id: "Amplifier_Operational:TL074".to_owned(),
                        value: "TL074".to_owned(),
                        footprint: None,
                        assembly_bucket: AssemblyBucket::ExtendedSmd,
                        sourcing: Sourcing::default(),
                        units: vec![
                            UnitSpec {
                                unit_number: 1,
                                name: Some("A".to_owned()),
                                block: Some("input_preamp".to_owned()),
                                pins: vec![PinSpec {
                                    number: "3".to_owned(),
                                    name: "+".to_owned(),
                                    electrical_type: PinElectricalType::default(),
                                }],
                            },
                            UnitSpec {
                                unit_number: 2,
                                name: Some("B".to_owned()),
                                block: Some("input_preamp".to_owned()),
                                pins: vec![PinSpec {
                                    number: "5".to_owned(),
                                    name: "+".to_owned(),
                                    electrical_type: PinElectricalType::default(),
                                }],
                            },
                        ],
                    },
                    BatchOp::AddNet {
                        name: "PRE".to_owned(),
                        net_class: None,
                        power_rail: None,
                    },
                ],
                save: false,
            },
            ExecutionMode::Headless,
        );
        assert!(resp.ok);
        circuit
    }

    #[test]
    fn resolves_focus_and_highlight_targets_by_name_and_uuid() {
        let circuit = sample_circuit();
        let comp = &circuit.components[0];
        let unit2 = &comp.units[1];
        let block = &circuit.blocks[0];
        let net = &circuit.nets[0];

        // Component by refdes and UUID
        let c_by_name = resolve_focus_target(&circuit, " U1 ").unwrap();
        let c_by_id = resolve_focus_target(&circuit, &comp.id).unwrap();
        assert_eq!(c_by_name.kind, ViewportTargetKind::Component);
        assert_eq!(c_by_name.id, comp.id);
        assert_eq!(c_by_name.label, "U1");
        assert_eq!(c_by_id, c_by_name);

        // Unit by `<refdes>.<unit>`, `<cmp_id>.<unit>`, and UUID
        let u_by_ref = resolve_focus_target(&circuit, "U1.2").unwrap();
        let u_by_cmp_id = resolve_focus_target(&circuit, &format!("{}.2", comp.id)).unwrap();
        let u_by_id = resolve_focus_target(&circuit, &unit2.id).unwrap();
        assert_eq!(u_by_ref.kind, ViewportTargetKind::Unit);
        assert_eq!(u_by_ref.id, unit2.id);
        assert_eq!(u_by_ref.label, "U1.2");
        assert_eq!(u_by_cmp_id, u_by_ref);
        assert_eq!(u_by_id, u_by_ref);

        // Block by name and UUID (allowed for focus, rejected for highlight)
        let b_by_name = resolve_focus_target(&circuit, "input_preamp").unwrap();
        let b_by_id = resolve_focus_target(&circuit, &block.id).unwrap();
        assert_eq!(b_by_name.kind, ViewportTargetKind::Block);
        assert_eq!(b_by_name.id, block.id);
        assert_eq!(b_by_name.label, "input_preamp");
        assert_eq!(b_by_id, b_by_name);

        let err_b_name = resolve_highlight_target(&circuit, "input_preamp").unwrap_err();
        assert!(matches!(err_b_name, CoreError::Validation(_)));
        let err_b_id = resolve_highlight_target(&circuit, &block.id).unwrap_err();
        assert!(matches!(err_b_id, CoreError::Validation(_)));

        // Net by name and UUID
        let n_by_name = resolve_focus_target(&circuit, "PRE").unwrap();
        let n_by_id = resolve_focus_target(&circuit, &net.id).unwrap();
        assert_eq!(n_by_name.kind, ViewportTargetKind::Net);
        assert_eq!(n_by_name.id, net.id);
        assert_eq!(n_by_name.label, "PRE");
        assert_eq!(n_by_id, n_by_name);

        // Deduplicated highlight list preserves order
        let deduped = resolve_highlight_targets(
            &circuit,
            &[
                "U1".to_owned(),
                comp.id.clone(),
                "PRE".to_owned(),
                unit2.id.clone(),
                "U1.2".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(deduped.len(), 3);
        assert_eq!(deduped[0].label, "U1");
        assert_eq!(deduped[1].label, "PRE");
        assert_eq!(deduped[2].label, "U1.2");

        // Accepts &[&str] directly via impl AsRef<str>
        let from_strs = resolve_highlight_targets(&circuit, &["U1", "PRE"]).unwrap();
        assert_eq!(from_strs.len(), 2);
        assert_eq!(from_strs[0].label, "U1");
        assert_eq!(from_strs[1].label, "PRE");

        // Validation and NotFound errors
        assert!(matches!(
            resolve_focus_target(&circuit, "   "),
            Err(CoreError::Validation(_))
        ));
        assert!(matches!(
            resolve_focus_target(&circuit, "NO_SUCH_TARGET"),
            Err(CoreError::NotFound {
                kind: "viewport_target",
                ..
            })
        ));
        assert!(matches!(
            resolve_focus_target(&circuit, "U1.99"),
            Err(CoreError::NotFound {
                kind: "viewport_target",
                ..
            })
        ));
    }
}
