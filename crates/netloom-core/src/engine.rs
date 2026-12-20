//! Core command execution engine with dual UUID-or-name addressing, atomic batch rollback,
//! optimistic concurrency (`expected_revision`), and progressive-discovery `describe`.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::erc::{ErcRule, run_erc};
use crate::error::CoreError;
use crate::export::{ExportOptions, export_to_dir};
use crate::model::{
    AssemblyBucket, Block, Circuit, Component, ErcWaiver, Net, Pin, PinState, ReviewMessage,
    ReviewPin, ReviewTarget, Sourcing, Unit,
};
use crate::projection::CircuitProjection;
use crate::protocol::{
    BatchOp, BatchResult, BlockSummary, ComponentSummary, DescribeResult, DescribeSummary,
    ExecutionMode, NetSummary, Request, Response, ResponseData, ResponseMeta, ReviewPinAction,
    ReviewTargetSpec, SaveResult, UnitSpec, UnitSummary, ViewportFocusResult,
    ViewportHighlightResult, ViewportStateResult,
};
use crate::symbol::{SymbolLibrary, SymbolRefreshOptions, refresh_lockfile};

/// Executes a `Request` against a `Circuit` in memory (with an empty symbol lockfile),
/// returning a uniform `Response`.
pub fn execute(circuit: &mut Circuit, request: Request, mode: ExecutionMode) -> Response {
    let mut empty_symbols = SymbolLibrary::new();
    execute_with_symbols(circuit, &mut empty_symbols, request, mode)
}

/// Executes a `Request` against a `Circuit`, its flattened `SymbolLibrary` lockfile, and a
/// persistent `:memory:` `CircuitProjection`, keeping the projection atomically synchronized
/// after every successful `Request::Batch` mutation and serving `Request::Query` from it.
pub fn execute_with_projection(
    circuit: &mut Circuit,
    symbols: &mut SymbolLibrary,
    projection: &mut CircuitProjection,
    request: Request,
    mode: ExecutionMode,
) -> Response {
    match request {
        Request::Query { sql } => {
            if projection.synced_revision() != Some(circuit.revision)
                && let Err(err) = projection.sync(circuit)
            {
                return Response::failure(
                    ResponseMeta {
                        mode,
                        revision: circuit.revision,
                        dirty: false,
                    },
                    &err,
                );
            }
            match projection.query(&sql) {
                Ok(result) => Response::success(
                    ResponseMeta {
                        mode,
                        revision: circuit.revision,
                        dirty: false,
                    },
                    ResponseData::Query(result),
                ),
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode,
                        revision: circuit.revision,
                        dirty: false,
                    },
                    &err,
                ),
            }
        }
        other => {
            let is_mutating = matches!(other, Request::Batch { .. } | Request::ReviewPin { .. });
            let resp = execute_with_symbols(circuit, symbols, other, mode);
            if is_mutating
                && resp.ok
                && let Err(err) = projection.sync(circuit)
            {
                return Response::failure(
                    ResponseMeta {
                        mode,
                        revision: circuit.revision,
                        dirty: mode == ExecutionMode::Ipc,
                    },
                    &err,
                );
            }
            resp
        }
    }
}

/// Executes read-only-circuit `Request` variants (`Describe`, `Check`, and `SymbolRefresh`)
/// against an immutable `&Circuit` and mutable `&mut SymbolLibrary`.
///
/// Returns `None` for requests that mutate `Circuit` or require a SQLite projection / persistence
/// context (`Batch`, `ReviewPin`, `Query`, `Save`, `Export`, `Viewport*`).
pub fn execute_read_only(
    circuit: &Circuit,
    symbols: &mut SymbolLibrary,
    request: Request,
    mode: ExecutionMode,
) -> Option<Response> {
    match request {
        Request::Describe { search } => {
            let result = build_describe(circuit, search.as_deref());
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            Some(Response::success(meta, ResponseData::Describe(result)))
        }
        Request::Check => {
            let report = run_erc(circuit);
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            Some(Response::success(meta, ResponseData::Check(report)))
        }
        Request::SymbolRefresh {
            kicad_lib_dirs,
            local_sym_files,
            custom_symbols,
            requested_symbols,
            skip_malformed,
        } => {
            let options = SymbolRefreshOptions {
                kicad_lib_dirs: kicad_lib_dirs.into_iter().map(PathBuf::from).collect(),
                local_sym_files: local_sym_files.into_iter().map(PathBuf::from).collect(),
                custom_symbols,
                requested_symbols,
                skip_malformed,
            };
            let resp = match refresh_lockfile(symbols, circuit, &options) {
                Ok((new_lib, report)) => {
                    *symbols = new_lib;
                    let meta = ResponseMeta {
                        mode,
                        revision: circuit.revision,
                        dirty: false,
                    };
                    Response::success(meta, ResponseData::SymbolRefresh(report))
                }
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode,
                        revision: circuit.revision,
                        dirty: false,
                    },
                    &err,
                ),
            };
            Some(resp)
        }
        _ => None,
    }
}

/// Executes a `Request` against a `Circuit` and its flattened `SymbolLibrary` lockfile in memory,
/// returning a uniform `Response`.
///
/// - For `Request::Batch`: validates `expected_revision`, executes all operations atomically on a
///   working copy (eagerly populating Units and Pins from `symbols` when a Component's `symbol_id`
///   is locked), increments `circuit.revision` on success, or rolls back completely on error.
///   In `ExecutionMode::Ipc`, marks `meta.dirty = true` on mutation; in `ExecutionMode::Headless`,
///   `meta.dirty = false` because callers persist immediately.
/// - For `Request::Describe`: reads the Circuit without mutating it.
/// - For `Request::Query`: builds a derived `:memory:` SQLite projection from the Circuit and
///   executes a read-only SQL query against it.
/// - For `Request::SymbolRefresh`: resolves and flattens Symbol Definitions into `symbols`.
pub fn execute_with_symbols(
    circuit: &mut Circuit,
    symbols: &mut SymbolLibrary,
    request: Request,
    mode: ExecutionMode,
) -> Response {
    match request {
        Request::Batch {
            expected_revision,
            ops,
            ..
        } => execute_batch(circuit, symbols, expected_revision, &ops, mode),
        request @ (Request::Describe { .. } | Request::Check | Request::SymbolRefresh { .. }) => {
            execute_read_only(circuit, symbols, request, mode)
                .expect("execute_read_only handles Describe, Check, and SymbolRefresh")
        }
        Request::Query { sql } => {
            let outcome = CircuitProjection::from_circuit(circuit).and_then(|p| p.query(&sql));
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            match outcome {
                Ok(result) => Response::success(meta, ResponseData::Query(result)),
                Err(err) => Response::failure(meta, &err),
            }
        }
        Request::ReviewPin { action } => execute_review_pin(circuit, action, mode),
        Request::Save => Response::success(
            ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            },
            ResponseData::Save(SaveResult {
                saved: false,
                already_saved: true,
                saved_files: Vec::new(),
            }),
        ),
        Request::Export {
            net,
            sch,
            bom,
            out_dir,
        } => {
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            let target_dir = out_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| PathBuf::from("."), PathBuf::from);
            match export_to_dir(
                circuit,
                symbols,
                None,
                "",
                &target_dir,
                ExportOptions { net, sch, bom },
            ) {
                Ok(result) => Response::success(meta, ResponseData::Export(result)),
                Err(err) => Response::failure(meta, &err),
            }
        }
        Request::ViewportState => {
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            Response::success(
                meta,
                ResponseData::ViewportState(Box::new(ViewportStateResult::gui_not_running())),
            )
        }
        Request::ViewportFocus { .. } => {
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            Response::success(
                meta,
                ResponseData::ViewportFocus(ViewportFocusResult::gui_not_running()),
            )
        }
        Request::ViewportHighlight { .. } => {
            let meta = ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            };
            Response::success(
                meta,
                ResponseData::ViewportHighlight(ViewportHighlightResult::gui_not_running()),
            )
        }
    }
}

fn next_revision(current: u64) -> Result<u64, CoreError> {
    current.checked_add(1).ok_or_else(|| {
        CoreError::Validation(
            "circuit revision overflowed u64::MAX; reset `revision` in .circuit.yaml before mutating"
                .into(),
        )
    })
}

fn execute_batch(
    circuit: &mut Circuit,
    symbols: &SymbolLibrary,
    expected_revision: Option<u64>,
    ops: &[BatchOp],
    mode: ExecutionMode,
) -> Response {
    if let Some(expected) = expected_revision
        && expected != circuit.revision
    {
        let err = CoreError::Conflict {
            expected,
            actual: circuit.revision,
        };
        return Response::failure(
            ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            },
            &err,
        );
    }

    let mut working = circuit.clone();
    for op in ops {
        if let Err(err) = apply_op(&mut working, symbols, op) {
            return Response::failure(
                ResponseMeta {
                    mode,
                    revision: circuit.revision,
                    dirty: false,
                },
                &err,
            );
        }
    }

    match next_revision(working.revision) {
        Ok(next) => working.revision = next,
        Err(err) => {
            return Response::failure(
                ResponseMeta {
                    mode,
                    revision: circuit.revision,
                    dirty: false,
                },
                &err,
            );
        }
    }
    *circuit = working;

    let meta = ResponseMeta {
        mode,
        revision: circuit.revision,
        dirty: mode == ExecutionMode::Ipc,
    };
    Response::success(
        meta,
        ResponseData::Batch(BatchResult {
            applied_ops: ops.len(),
            revision: circuit.revision,
        }),
    )
}

fn apply_op(circuit: &mut Circuit, symbols: &SymbolLibrary, op: &BatchOp) -> Result<(), CoreError> {
    match op {
        BatchOp::AddBlock {
            name,
            parent_block,
            description,
        } => apply_add_block(
            circuit,
            name,
            parent_block.as_deref(),
            description.as_deref(),
        ),
        BatchOp::RenameBlock { block, new_name } => apply_rename_block(circuit, block, new_name),
        BatchOp::RemoveBlock { block } => apply_remove_block(circuit, block),
        BatchOp::AddComponent {
            refdes,
            symbol_id,
            value,
            footprint,
            assembly_bucket,
            sourcing,
            units,
        } => apply_add_component(
            circuit,
            symbols,
            refdes,
            symbol_id,
            value,
            footprint.as_deref(),
            *assembly_bucket,
            sourcing,
            units,
        ),
        BatchOp::UpdateComponent {
            component,
            refdes,
            value,
            footprint,
            assembly_bucket,
            sourcing,
        } => apply_update_component(
            circuit,
            component,
            refdes.as_deref(),
            value.as_deref(),
            footprint.as_ref(),
            *assembly_bucket,
            sourcing.as_ref(),
        ),
        BatchOp::RemoveComponent { component } => apply_remove_component(circuit, component),
        BatchOp::AssignUnitBlock { unit, block } => {
            apply_assign_unit_block(circuit, unit, block.as_deref())
        }
        BatchOp::AddNet {
            name,
            net_class,
            power_rail,
        } => apply_add_net(circuit, name, net_class.as_deref(), *power_rail),
        BatchOp::RenameNet { net, new_name } => apply_rename_net(circuit, net, new_name),
        BatchOp::RemoveNet { net } => apply_remove_net(circuit, net),
        BatchOp::ConnectPin { pin, net } => {
            let net_idx = resolve_net_index(circuit, net)?;
            let net_name = circuit.nets[net_idx].name.clone();
            let (ci, ui, pi) = resolve_pin_indices(circuit, pin)?;
            circuit.components[ci].units[ui].pins[pi].state = PinState::Connected { net: net_name };
            Ok(())
        }
        BatchOp::DisconnectPin { pin } => {
            let (ci, ui, pi) = resolve_pin_indices(circuit, pin)?;
            circuit.components[ci].units[ui].pins[pi].state = PinState::Floating;
            Ok(())
        }
        BatchOp::SetPinNoConnect { pin } => {
            let (ci, ui, pi) = resolve_pin_indices(circuit, pin)?;
            circuit.components[ci].units[ui].pins[pi].state = PinState::NoConnect;
            Ok(())
        }
        BatchOp::AddErcWaiver {
            rule,
            target,
            rationale,
            author,
        } => apply_add_erc_waiver(circuit, rule, target, rationale, author.as_deref()),
        BatchOp::RemoveErcWaiver { waiver } => apply_remove_erc_waiver(circuit, waiver),
    }
}

fn execute_review_pin(
    circuit: &mut Circuit,
    action: ReviewPinAction,
    mode: ExecutionMode,
) -> Response {
    let mut working = circuit.clone();
    let result = match action {
        ReviewPinAction::Add {
            target,
            author,
            body,
            owner,
        } => apply_add_review_pin(&mut working, target, &author, &body, owner.as_deref()),
        ReviewPinAction::Reply { id, author, body } => {
            apply_reply_review_pin(&mut working, &id, &author, &body)
        }
        ReviewPinAction::Resolve {
            id,
            resolved,
            author,
            note,
        } => apply_resolve_review_pin(
            &mut working,
            &id,
            resolved,
            author.as_deref(),
            note.as_deref(),
        ),
    };

    match result {
        Ok(pin) => {
            match next_revision(working.revision) {
                Ok(next) => working.revision = next,
                Err(err) => {
                    return Response::failure(
                        ResponseMeta {
                            mode,
                            revision: circuit.revision,
                            dirty: false,
                        },
                        &err,
                    );
                }
            }
            *circuit = working;
            Response::success(
                ResponseMeta {
                    mode,
                    revision: circuit.revision,
                    dirty: mode == ExecutionMode::Ipc,
                },
                ResponseData::ReviewPin(pin),
            )
        }
        Err(err) => Response::failure(
            ResponseMeta {
                mode,
                revision: circuit.revision,
                dirty: false,
            },
            &err,
        ),
    }
}

fn apply_add_erc_waiver(
    circuit: &mut Circuit,
    rule: &str,
    target: &str,
    rationale: &str,
    author: Option<&str>,
) -> Result<(), CoreError> {
    let parsed_rule = ErcRule::parse(rule).ok_or_else(|| {
        CoreError::Validation(format!(
            "unknown ERC rule '{rule}'; expected one of floating_pin, undriven_power_rail, pin_electrical_conflict, missing_smd_lcsc, missing_smd_footprint, unused_multi_unit"
        ))
    })?;
    let trimmed_target = target.trim();
    if trimmed_target.is_empty() {
        return Err(CoreError::Validation(
            "ERC waiver target cannot be empty".into(),
        ));
    }
    let trimmed_rationale = rationale.trim();
    if trimmed_rationale.is_empty() {
        return Err(CoreError::Validation(
            "ERC waiver rationale cannot be empty".into(),
        ));
    }
    if circuit
        .erc_waivers
        .iter()
        .any(|w| w.rule == parsed_rule.as_str() && w.target == trimmed_target)
    {
        return Err(CoreError::Validation(format!(
            "duplicate ERC waiver for rule '{}' on target '{trimmed_target}'",
            parsed_rule.as_str()
        )));
    }

    circuit.erc_waivers.push(ErcWaiver::new(
        parsed_rule.as_str(),
        trimmed_target,
        trimmed_rationale,
        author.map(str::trim).filter(|s| !s.is_empty()),
    ));
    Ok(())
}

fn apply_remove_erc_waiver(circuit: &mut Circuit, waiver_id: &str) -> Result<(), CoreError> {
    let Some(idx) = circuit.erc_waivers.iter().position(|w| w.id == waiver_id) else {
        return Err(CoreError::NotFound {
            kind: "erc_waiver",
            target: waiver_id.to_owned(),
        });
    };
    circuit.erc_waivers.remove(idx);
    Ok(())
}

fn apply_add_review_pin(
    circuit: &mut Circuit,
    target_spec: ReviewTargetSpec,
    author: &str,
    body: &str,
    owner: Option<&str>,
) -> Result<ReviewPin, CoreError> {
    let author = author.trim();
    if author.is_empty() {
        return Err(CoreError::Validation(
            "review pin author cannot be empty".into(),
        ));
    }
    let body = body.trim();
    if body.is_empty() {
        return Err(CoreError::Validation(
            "review pin message body cannot be empty".into(),
        ));
    }

    let resolved_target = match target_spec {
        ReviewTargetSpec::Circuit => ReviewTarget::Circuit,
        ReviewTargetSpec::Block { target } => {
            let idx = resolve_block_index(circuit, &target)?;
            ReviewTarget::Block {
                id: circuit.blocks[idx].id.clone(),
            }
        }
        ReviewTargetSpec::Component { target } => {
            let idx = resolve_component_index(circuit, &target)?;
            ReviewTarget::Component {
                id: circuit.components[idx].id.clone(),
            }
        }
        ReviewTargetSpec::Unit { target } => {
            let (ci, ui) = resolve_unit_indices(circuit, &target)?;
            ReviewTarget::Unit {
                id: circuit.components[ci].units[ui].id.clone(),
            }
        }
        ReviewTargetSpec::Pin { target } => {
            let (ci, ui, pi) = resolve_pin_indices(circuit, &target)?;
            ReviewTarget::Pin {
                component_id: circuit.components[ci].id.clone(),
                pin_number: circuit.components[ci].units[ui].pins[pi].number.clone(),
            }
        }
        ReviewTargetSpec::Net { target } => {
            let idx = resolve_net_index(circuit, &target)?;
            ReviewTarget::Net {
                id: circuit.nets[idx].id.clone(),
            }
        }
    };

    let pin = ReviewPin::new(
        resolved_target,
        author,
        body,
        owner.map(str::trim).filter(|s| !s.is_empty()),
    );
    circuit.review_pins.push(pin.clone());
    Ok(pin)
}

fn apply_reply_review_pin(
    circuit: &mut Circuit,
    id: &str,
    author: &str,
    body: &str,
) -> Result<ReviewPin, CoreError> {
    let author = author.trim();
    if author.is_empty() {
        return Err(CoreError::Validation(
            "review pin reply author cannot be empty".into(),
        ));
    }
    let body = body.trim();
    if body.is_empty() {
        return Err(CoreError::Validation(
            "review pin reply body cannot be empty".into(),
        ));
    }

    let Some(pin) = circuit.review_pins.iter_mut().find(|p| p.id == id) else {
        return Err(CoreError::NotFound {
            kind: "review_pin",
            target: id.to_owned(),
        });
    };
    pin.messages.push(ReviewMessage {
        author: author.to_owned(),
        body: body.to_owned(),
    });
    Ok(pin.clone())
}

fn apply_resolve_review_pin(
    circuit: &mut Circuit,
    id: &str,
    resolved: bool,
    author: Option<&str>,
    note: Option<&str>,
) -> Result<ReviewPin, CoreError> {
    let Some(pin) = circuit.review_pins.iter_mut().find(|p| p.id == id) else {
        return Err(CoreError::NotFound {
            kind: "review_pin",
            target: id.to_owned(),
        });
    };
    pin.resolved = resolved;
    if let Some(note_body) = note.map(str::trim).filter(|s| !s.is_empty()) {
        let note_author = author
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(pin.owner.as_deref())
            .unwrap_or("system");
        pin.messages.push(ReviewMessage {
            author: note_author.to_owned(),
            body: note_body.to_owned(),
        });
    }
    Ok(pin.clone())
}

fn apply_add_block(
    circuit: &mut Circuit,
    name: &str,
    parent_block: Option<&str>,
    description: Option<&str>,
) -> Result<(), CoreError> {
    if name.trim().is_empty() {
        return Err(CoreError::Validation("block name cannot be empty".into()));
    }
    if circuit.blocks.iter().any(|b| b.name == name) {
        return Err(CoreError::Validation(format!(
            "duplicate block name: {name}"
        )));
    }
    let resolved_parent = match parent_block {
        Some(parent) => {
            let idx = resolve_block_index(circuit, parent)?;
            Some(circuit.blocks[idx].name.clone())
        }
        None => None,
    };
    circuit
        .blocks
        .push(Block::new(name, resolved_parent.as_deref(), description));
    Ok(())
}

fn apply_rename_block(circuit: &mut Circuit, block: &str, new_name: &str) -> Result<(), CoreError> {
    if new_name.trim().is_empty() {
        return Err(CoreError::Validation("block name cannot be empty".into()));
    }
    let idx = resolve_block_index(circuit, block)?;
    let old_name = circuit.blocks[idx].name.clone();
    if old_name == new_name {
        return Ok(());
    }
    if circuit.blocks.iter().any(|b| b.name == new_name) {
        return Err(CoreError::Validation(format!(
            "duplicate block name: {new_name}"
        )));
    }
    new_name.clone_into(&mut circuit.blocks[idx].name);
    for child in &mut circuit.blocks {
        if child.parent_block.as_deref() == Some(old_name.as_str()) {
            child.parent_block = Some(new_name.to_owned());
        }
    }
    for comp in &mut circuit.components {
        for unit in &mut comp.units {
            if unit.block.as_deref() == Some(old_name.as_str()) {
                unit.block = Some(new_name.to_owned());
            }
        }
    }
    Ok(())
}

fn apply_remove_block(circuit: &mut Circuit, block: &str) -> Result<(), CoreError> {
    let idx = resolve_block_index(circuit, block)?;
    let block_name = circuit.blocks[idx].name.clone();
    let block_id = circuit.blocks[idx].id.clone();

    if circuit
        .blocks
        .iter()
        .any(|b| b.parent_block.as_deref() == Some(block_name.as_str()))
    {
        return Err(CoreError::Validation(format!(
            "cannot remove block '{block_name}' while child blocks still reference it"
        )));
    }

    circuit.blocks.remove(idx);
    for comp in &mut circuit.components {
        for unit in &mut comp.units {
            if unit.block.as_deref() == Some(block_name.as_str()) {
                unit.block = None;
            }
        }
    }
    for pin in &mut circuit.review_pins {
        if matches!(&pin.target, ReviewTarget::Block { id } if *id == block_id) {
            pin.orphaned = true;
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit rendering/mutation parameters kept flat without wrapper struct"
)]
fn apply_add_component(
    circuit: &mut Circuit,
    symbols: &SymbolLibrary,
    refdes: &str,
    symbol_id: &str,
    value: &str,
    footprint: Option<&str>,
    assembly_bucket: AssemblyBucket,
    sourcing: &Sourcing,
    units: &[UnitSpec],
) -> Result<(), CoreError> {
    if refdes.trim().is_empty() {
        return Err(CoreError::Validation(
            "component refdes cannot be empty".into(),
        ));
    }
    if circuit.components.iter().any(|c| c.refdes == refdes) {
        return Err(CoreError::Validation(format!(
            "duplicate component refdes: {refdes}"
        )));
    }
    if let Some((lib_name, _)) = symbol_id.split_once(':') {
        crate::path_safety::validate_path_segment(lib_name, "symbol library name")?;
    }

    let built_units = if let Some(sym_def) = symbols.get(symbol_id) {
        instantiate_units_from_lockfile(circuit, refdes, sym_def, units)?
    } else if units.is_empty() {
        return Err(CoreError::NotFound {
            kind: "symbol",
            target: symbol_id.to_owned(),
        });
    } else {
        instantiate_units_from_specs(circuit, refdes, units)?
    };

    circuit.components.push(Component::new(
        refdes,
        symbol_id,
        value,
        footprint,
        assembly_bucket,
        sourcing.clone(),
        built_units,
    ));
    Ok(())
}

fn instantiate_units_from_lockfile(
    circuit: &Circuit,
    refdes: &str,
    sym_def: &crate::symbol::SymbolDefinition,
    overrides: &[UnitSpec],
) -> Result<Vec<Unit>, CoreError> {
    let mut built_units = sym_def.instantiate_units();
    let mut seen_override_units = HashSet::new();

    for spec in overrides {
        if !seen_override_units.insert(spec.unit_number) {
            return Err(CoreError::Validation(format!(
                "duplicate unit number {} on component '{refdes}'",
                spec.unit_number
            )));
        }
        let Some(target) = built_units
            .iter_mut()
            .find(|u| u.unit_number == spec.unit_number)
        else {
            return Err(CoreError::Validation(format!(
                "unit {} does not exist on locked symbol '{}' for component '{refdes}'",
                spec.unit_number, sym_def.symbol_id
            )));
        };
        if let Some(block) = &spec.block {
            let b_idx = resolve_block_index(circuit, block)?;
            target.block = Some(circuit.blocks[b_idx].name.clone());
        }
        if let Some(name) = &spec.name {
            target.name = Some(name.clone());
        }
    }

    Ok(built_units)
}

fn instantiate_units_from_specs(
    circuit: &Circuit,
    refdes: &str,
    units: &[UnitSpec],
) -> Result<Vec<Unit>, CoreError> {
    let mut seen_unit_numbers = HashSet::new();
    let mut seen_pin_numbers = HashSet::new();
    let mut built_units = Vec::with_capacity(units.len());

    for u in units {
        if !seen_unit_numbers.insert(u.unit_number) {
            return Err(CoreError::Validation(format!(
                "duplicate unit number {} on component '{refdes}'",
                u.unit_number
            )));
        }
        let resolved_block = match &u.block {
            Some(b) => {
                let b_idx = resolve_block_index(circuit, b)?;
                Some(circuit.blocks[b_idx].name.clone())
            }
            None => None,
        };
        let mut pins = Vec::with_capacity(u.pins.len());
        for p in &u.pins {
            if !seen_pin_numbers.insert(p.number.as_str()) {
                return Err(CoreError::Validation(format!(
                    "duplicate pin number '{}' on component '{refdes}'",
                    p.number
                )));
            }
            pins.push(Pin::new(
                p.number.clone(),
                p.name.clone(),
                p.electrical_type,
            ));
        }
        built_units.push(Unit::new(
            u.unit_number,
            u.name.as_deref(),
            resolved_block.as_deref(),
            pins,
        ));
    }

    Ok(built_units)
}

fn apply_update_component(
    circuit: &mut Circuit,
    component: &str,
    refdes: Option<&str>,
    value: Option<&str>,
    footprint: Option<&Option<String>>,
    assembly_bucket: Option<AssemblyBucket>,
    sourcing: Option<&Sourcing>,
) -> Result<(), CoreError> {
    let idx = resolve_component_index(circuit, component)?;
    if let Some(new_refdes) = refdes {
        if new_refdes.trim().is_empty() {
            return Err(CoreError::Validation(
                "component refdes cannot be empty".into(),
            ));
        }
        if circuit.components[idx].refdes != new_refdes
            && circuit.components.iter().any(|c| c.refdes == new_refdes)
        {
            return Err(CoreError::Validation(format!(
                "duplicate component refdes: {new_refdes}"
            )));
        }
        new_refdes.clone_into(&mut circuit.components[idx].refdes);
    }
    let comp = &mut circuit.components[idx];
    if let Some(v) = value {
        v.clone_into(&mut comp.value);
    }
    if let Some(fp) = footprint {
        comp.footprint.clone_from(fp);
    }
    if let Some(bucket) = assembly_bucket {
        comp.assembly_bucket = bucket;
    }
    if let Some(src) = sourcing {
        comp.sourcing = src.clone();
    }
    Ok(())
}

fn apply_remove_component(circuit: &mut Circuit, component: &str) -> Result<(), CoreError> {
    let idx = resolve_component_index(circuit, component)?;
    let removed = circuit.components.remove(idx);
    let unit_ids: HashSet<&str> = removed.units.iter().map(|u| u.id.as_str()).collect();

    for pin in &mut circuit.review_pins {
        let is_orphaned = match &pin.target {
            ReviewTarget::Component { id } => *id == removed.id,
            ReviewTarget::Unit { id } => unit_ids.contains(id.as_str()),
            ReviewTarget::Pin { component_id, .. } => *component_id == removed.id,
            _ => false,
        };
        if is_orphaned {
            pin.orphaned = true;
        }
    }
    Ok(())
}

fn apply_assign_unit_block(
    circuit: &mut Circuit,
    unit: &str,
    block: Option<&str>,
) -> Result<(), CoreError> {
    let (comp_idx, unit_idx) = resolve_unit_indices(circuit, unit)?;
    let resolved_block = match block {
        Some(target) => {
            let b_idx = resolve_block_index(circuit, target)?;
            Some(circuit.blocks[b_idx].name.clone())
        }
        None => None,
    };
    circuit.components[comp_idx].units[unit_idx].block = resolved_block;
    Ok(())
}

fn apply_add_net(
    circuit: &mut Circuit,
    name: &str,
    net_class: Option<&str>,
    power_rail: Option<crate::model::PowerRail>,
) -> Result<(), CoreError> {
    if name.trim().is_empty() {
        return Err(CoreError::Validation("net name cannot be empty".into()));
    }
    if circuit.nets.iter().any(|n| n.name == name) {
        return Err(CoreError::Validation(format!("duplicate net name: {name}")));
    }
    let net = match power_rail {
        Some(pr) => Net::power_rail(name, net_class, pr.drive),
        None => Net::new(name, net_class),
    };
    circuit.nets.push(net);
    Ok(())
}

fn apply_rename_net(circuit: &mut Circuit, net: &str, new_name: &str) -> Result<(), CoreError> {
    if new_name.trim().is_empty() {
        return Err(CoreError::Validation("net name cannot be empty".into()));
    }
    let idx = resolve_net_index(circuit, net)?;
    let old_name = circuit.nets[idx].name.clone();
    if old_name == new_name {
        return Ok(());
    }
    if circuit.nets.iter().any(|n| n.name == new_name) {
        return Err(CoreError::Validation(format!(
            "duplicate net name: {new_name}"
        )));
    }
    new_name.clone_into(&mut circuit.nets[idx].name);
    for comp in &mut circuit.components {
        for unit in &mut comp.units {
            for pin in &mut unit.pins {
                if matches!(&pin.state, PinState::Connected { net } if *net == old_name) {
                    pin.state = PinState::Connected {
                        net: new_name.to_owned(),
                    };
                }
            }
        }
    }
    Ok(())
}

fn apply_remove_net(circuit: &mut Circuit, net: &str) -> Result<(), CoreError> {
    let idx = resolve_net_index(circuit, net)?;
    let removed = circuit.nets.remove(idx);
    for comp in &mut circuit.components {
        for unit in &mut comp.units {
            for pin in &mut unit.pins {
                if matches!(&pin.state, PinState::Connected { net } if *net == removed.name) {
                    pin.state = PinState::Floating;
                }
            }
        }
    }
    for rp in &mut circuit.review_pins {
        if matches!(&rp.target, ReviewTarget::Net { id } if *id == removed.id) {
            rp.orphaned = true;
        }
    }
    Ok(())
}

fn resolve_block_index(circuit: &Circuit, target: &str) -> Result<usize, CoreError> {
    circuit
        .blocks
        .iter()
        .position(|b| b.id == target || b.name == target)
        .ok_or_else(|| CoreError::NotFound {
            kind: "block",
            target: target.to_owned(),
        })
}

fn resolve_component_index(circuit: &Circuit, target: &str) -> Result<usize, CoreError> {
    circuit
        .components
        .iter()
        .position(|c| c.id == target || c.refdes == target)
        .ok_or_else(|| CoreError::NotFound {
            kind: "component",
            target: target.to_owned(),
        })
}

fn resolve_net_index(circuit: &Circuit, target: &str) -> Result<usize, CoreError> {
    circuit
        .nets
        .iter()
        .position(|n| n.id == target || n.name == target)
        .ok_or_else(|| CoreError::NotFound {
            kind: "net",
            target: target.to_owned(),
        })
}

fn resolve_unit_indices(circuit: &Circuit, target: &str) -> Result<(usize, usize), CoreError> {
    for (ci, comp) in circuit.components.iter().enumerate() {
        if let Some(ui) = comp.units.iter().position(|u| u.id == target) {
            return Ok((ci, ui));
        }
    }

    if let Some((comp_ref, unit_str)) = target.rsplit_once('.')
        && let Ok(unit_num) = unit_str.parse::<u32>()
    {
        let ci = resolve_component_index(circuit, comp_ref)?;
        if let Some(ui) = circuit.components[ci]
            .units
            .iter()
            .position(|u| u.unit_number == unit_num)
        {
            return Ok((ci, ui));
        }
    }

    Err(CoreError::NotFound {
        kind: "unit",
        target: target.to_owned(),
    })
}

fn resolve_pin_indices(
    circuit: &Circuit,
    target: &str,
) -> Result<(usize, usize, usize), CoreError> {
    let Some((comp_ref, pin_num)) = target.rsplit_once('.') else {
        return Err(CoreError::Validation(format!(
            "invalid pin address '{target}'; expected '<component>.<pin_number>'"
        )));
    };
    let ci = resolve_component_index(circuit, comp_ref)?;
    for (ui, unit) in circuit.components[ci].units.iter().enumerate() {
        if let Some(pi) = unit.pins.iter().position(|p| p.number == pin_num) {
            return Ok((ci, ui, pi));
        }
    }
    Err(CoreError::NotFound {
        kind: "pin",
        target: target.to_owned(),
    })
}

fn build_describe(circuit: &Circuit, search: Option<&str>) -> DescribeResult {
    let needle = search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let matches_needle = |haystack: &str| match &needle {
        None => true,
        Some(n) => haystack.to_lowercase().contains(n),
    };

    let summary = build_summary(circuit);
    let blocks = summarize_blocks(circuit, &matches_needle);
    let components = summarize_components(circuit, &matches_needle);
    let nets = summarize_nets(circuit, &matches_needle);
    let review_pins = circuit
        .review_pins
        .iter()
        .filter(|rp| {
            matches_needle(&rp.id)
                || rp.owner.as_deref().is_some_and(&matches_needle)
                || rp
                    .messages
                    .iter()
                    .any(|m| matches_needle(&m.author) || matches_needle(&m.body))
        })
        .cloned()
        .collect();

    DescribeResult {
        circuit_name: circuit.name.clone(),
        revision: circuit.revision,
        search: search.map(str::to_owned),
        summary,
        blocks,
        components,
        nets,
        review_pins,
    }
}

fn build_summary(circuit: &Circuit) -> DescribeSummary {
    let units: usize = circuit.components.iter().map(|c| c.units.len()).sum();
    let pins: usize = circuit
        .components
        .iter()
        .flat_map(|c| &c.units)
        .map(|u| u.pins.len())
        .sum();
    let power_rails = circuit
        .nets
        .iter()
        .filter(|n| n.power_rail.is_some())
        .count();

    DescribeSummary {
        blocks: circuit.blocks.len(),
        components: circuit.components.len(),
        units,
        pins,
        nets: circuit.nets.len(),
        power_rails,
        erc_waivers: circuit.erc_waivers.len(),
        review_pins: circuit.review_pins.len(),
    }
}

fn summarize_blocks(circuit: &Circuit, matches: &impl Fn(&str) -> bool) -> Vec<BlockSummary> {
    circuit
        .blocks
        .iter()
        .map(|b| {
            let mut assigned = Vec::new();
            for comp in &circuit.components {
                for unit in &comp.units {
                    if unit.block.as_deref() == Some(b.name.as_str()) {
                        assigned.push(format!("{}.{}", comp.refdes, unit.unit_number));
                    }
                }
            }
            BlockSummary {
                id: b.id.clone(),
                name: b.name.clone(),
                parent_block: b.parent_block.clone(),
                description: b.description.clone(),
                units: assigned,
            }
        })
        .filter(|b| {
            matches(&b.id)
                || matches(&b.name)
                || b.parent_block.as_deref().is_some_and(matches)
                || b.description.as_deref().is_some_and(matches)
                || b.units.iter().any(|u| matches(u))
        })
        .collect()
}

fn summarize_components(
    circuit: &Circuit,
    matches: &impl Fn(&str) -> bool,
) -> Vec<ComponentSummary> {
    circuit
        .components
        .iter()
        .map(|c| {
            let units = c
                .units
                .iter()
                .map(|u| {
                    let mut connected = 0;
                    let mut floating = 0;
                    let mut no_connect = 0;
                    for p in &u.pins {
                        match p.state {
                            PinState::Connected { .. } => connected += 1,
                            PinState::Floating => floating += 1,
                            PinState::NoConnect => no_connect += 1,
                        }
                    }
                    UnitSummary {
                        id: u.id.clone(),
                        unit_number: u.unit_number,
                        name: u.name.clone(),
                        block: u.block.clone(),
                        pin_count: u.pins.len(),
                        connected_pins: connected,
                        floating_pins: floating,
                        no_connect_pins: no_connect,
                    }
                })
                .collect();
            ComponentSummary {
                id: c.id.clone(),
                refdes: c.refdes.clone(),
                value: c.value.clone(),
                symbol_id: c.symbol_id.clone(),
                footprint: c.footprint.clone(),
                assembly_bucket: c.assembly_bucket,
                sourcing: c.sourcing.clone(),
                units,
            }
        })
        .filter(|c| {
            matches(&c.id)
                || matches(&c.refdes)
                || matches(&c.value)
                || matches(&c.symbol_id)
                || matches(c.assembly_bucket.as_str())
                || c.footprint.as_deref().is_some_and(matches)
                || sourcing_matches(&c.sourcing, matches)
                || c.units
                    .iter()
                    .any(|u| u.block.as_deref().is_some_and(matches))
        })
        .collect()
}

fn summarize_nets(circuit: &Circuit, matches: &impl Fn(&str) -> bool) -> Vec<NetSummary> {
    circuit
        .nets
        .iter()
        .map(|n| {
            let mut connected_pins = Vec::new();
            for comp in &circuit.components {
                for unit in &comp.units {
                    for pin in &unit.pins {
                        if matches!(&pin.state, PinState::Connected { net } if *net == n.name) {
                            connected_pins.push(format!("{}.{}", comp.refdes, pin.number));
                        }
                    }
                }
            }
            NetSummary {
                id: n.id.clone(),
                name: n.name.clone(),
                net_class: n.net_class.clone(),
                power_rail: n.power_rail,
                pins: connected_pins,
            }
        })
        .filter(|n| {
            matches(&n.id)
                || matches(&n.name)
                || n.net_class.as_deref().is_some_and(matches)
                || n.pins.iter().any(|p| matches(p))
        })
        .collect()
}

fn sourcing_matches(s: &Sourcing, f: &impl Fn(&str) -> bool) -> bool {
    [
        s.lcsc.as_deref(),
        s.mpn.as_deref(),
        s.manufacturer.as_deref(),
        s.vendor.as_deref(),
        s.vendor_sku.as_deref(),
        s.product_url.as_deref(),
        s.datasheet_url.as_deref(),
        s.datasheet_path.as_deref(),
        s.notes.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AssemblyBucket, Block, Component, Net, Pin, PinElectricalType, PinState, Sourcing, Unit,
    };

    fn make_pin(num: &str, state: PinState) -> Pin {
        Pin {
            number: num.into(),
            name: format!("P{num}"),
            electrical_type: PinElectricalType::Passive,
            state,
        }
    }

    #[test]
    fn execute_with_projection_syncs_when_circuit_revision_advances_out_of_band() {
        let mut circuit = Circuit::new("proj-sync");
        let mut symbols = SymbolLibrary::new();
        let mut projection = CircuitProjection::new().unwrap();
        projection.sync(&circuit).unwrap();

        // Advance circuit out-of-band so projection.synced_revision() != Some(circuit.revision)
        circuit.blocks.push(Block::new("PWR", None, None));
        circuit.revision = 1;

        let resp = execute_with_projection(
            &mut circuit,
            &mut symbols,
            &mut projection,
            Request::Query {
                sql: "SELECT name FROM blocks".into(),
            },
            ExecutionMode::Headless,
        );
        assert!(resp.ok);
        match resp.data {
            Some(ResponseData::Query(q)) => assert_eq!(q.rows.len(), 1),
            other => panic!("expected query data, got {other:?}"),
        }
    }

    #[test]
    fn execute_review_pin_increments_revision_from_zero_and_sets_dirty_by_mode() {
        let mut circuit = Circuit::new("rp-rev");
        assert_eq!(circuit.revision, 0);

        let resp_ipc = execute_review_pin(
            &mut circuit,
            ReviewPinAction::Add {
                target: ReviewTargetSpec::Circuit,
                author: "alice".into(),
                body: "check rails".into(),
                owner: Some("   ".into()),
            },
            ExecutionMode::Ipc,
        );
        assert!(resp_ipc.ok);
        assert_eq!(circuit.revision, 1);
        assert!(resp_ipc.meta.dirty);
        assert_eq!(circuit.review_pins[0].owner, None);

        let pin_id = circuit.review_pins[0].id.clone();
        let resp_headless = execute_review_pin(
            &mut circuit,
            ReviewPinAction::Resolve {
                id: pin_id,
                resolved: true,
                author: Some("   ".into()),
                note: Some("looks good".into()),
            },
            ExecutionMode::Headless,
        );
        assert!(resp_headless.ok);
        assert_eq!(circuit.revision, 2);
        assert!(!resp_headless.meta.dirty);
        assert_eq!(
            circuit.review_pins[0].messages.last().unwrap().author,
            "system"
        );
    }

    #[test]
    fn add_erc_waiver_checks_rule_and_target_uniqueness_and_trims_blank_author() {
        let mut circuit = Circuit::new("waiver-uniq");

        apply_add_erc_waiver(&mut circuit, "floating_pin", "R1.1", "ok", Some("   ")).unwrap();
        assert_eq!(circuit.erc_waivers[0].author, None);

        // Same rule, different target -> allowed
        apply_add_erc_waiver(&mut circuit, "floating_pin", "R1.2", "ok", Some("alice")).unwrap();
        assert_eq!(circuit.erc_waivers[1].author.as_deref(), Some("alice"));

        // Different rule, same target -> allowed
        apply_add_erc_waiver(&mut circuit, "missing_smd_lcsc", "R1.1", "ok", None).unwrap();

        // Exact duplicate (same rule + same target) -> rejected
        let dup = apply_add_erc_waiver(&mut circuit, "floating_pin", "R1.1", "again", None);
        assert!(matches!(dup, Err(CoreError::Validation(_))));
    }

    #[test]
    fn remove_block_only_clears_matching_block_and_update_component_allows_same_refdes() {
        let mut circuit = Circuit::new("blk-upd");
        circuit.blocks.push(Block::new("B1", None, None));
        circuit.blocks.push(Block::new("B2", None, None));
        circuit.components.push(Component {
            id: "c1".into(),
            refdes: "R1".into(),
            symbol_id: "Device:R".into(),
            value: "10k".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![Unit::new(1, None, Some("B1"), vec![])],
        });
        circuit.components.push(Component {
            id: "c2".into(),
            refdes: "R2".into(),
            symbol_id: "Device:R".into(),
            value: "20k".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![Unit::new(1, None, Some("B2"), vec![])],
        });

        apply_remove_block(&mut circuit, "B1").unwrap();
        assert_eq!(circuit.components[0].units[0].block, None);
        assert_eq!(circuit.components[1].units[0].block.as_deref(), Some("B2"));

        // Updating R1 with its own refdes is a no-op, not a duplicate error
        apply_update_component(
            &mut circuit,
            "R1",
            Some("R1"),
            Some("12k"),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(circuit.components[0].value, "12k");

        // Renaming R1 to existing R2 must fail
        assert!(matches!(
            apply_update_component(&mut circuit, "R1", Some("R2"), None, None, None, None),
            Err(CoreError::Validation(_))
        ));

        // resolve_unit_indices resolves second component (index 1, unit 0)
        let (ci, ui) = resolve_unit_indices(&circuit, "R2.1").unwrap();
        assert_eq!((ci, ui), (1, 0));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn build_describe_counts_pin_states_and_filters_every_field() {
        let mut circuit = Circuit::new("desc-search");
        circuit
            .blocks
            .push(Block::new("B_PARENT", None, Some("desc_parent")));
        circuit
            .blocks
            .push(Block::new("B_CHILD", Some("B_PARENT"), None));
        circuit.nets.push(Net::new("NET_A", Some("CLASS_ALPHA")));
        circuit.nets.push(Net::new("NET_B", None));

        circuit.components.push(Component {
            id: "c_u1".into(),
            refdes: "U1".into(),
            symbol_id: "Sym:First".into(),
            value: "VAL_FIRST".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![Unit::new(
                1,
                None,
                Some("B_PARENT"),
                vec![
                    make_pin(
                        "1",
                        PinState::Connected {
                            net: "NET_A".into(),
                        },
                    ),
                    make_pin(
                        "2",
                        PinState::Connected {
                            net: "NET_A".into(),
                        },
                    ),
                    make_pin("3", PinState::Floating),
                    make_pin("4", PinState::Floating),
                    make_pin("5", PinState::NoConnect),
                    make_pin("6", PinState::NoConnect),
                ],
            )],
        });
        circuit.components.push(Component {
            id: "c_u2".into(),
            refdes: "U2".into(),
            symbol_id: "Sym:UniqueSym".into(),
            value: "VAL_UNIQUE".into(),
            footprint: Some("FP_UNIQUE".into()),
            sourcing: Sourcing {
                lcsc: Some("LCSC_UNIQUE".into()),
                ..Sourcing::default()
            },
            assembly_bucket: AssemblyBucket::ExtendedSmd,
            units: vec![Unit::new(1, None, Some("B_CHILD"), vec![])],
        });

        let mut rp1 = ReviewPin::new(ReviewTarget::Circuit, "AUTH_Y", "BODY_Z", Some("OWN_X"));
        rp1.id = "rp_unique_1".into();
        circuit.review_pins.push(rp1);
        circuit.review_pins.push(ReviewPin::new(
            ReviewTarget::Circuit,
            "other_auth",
            "other_body",
            None,
        ));

        // Unfiltered describe checks all counts
        let all = build_describe(&circuit, None);
        assert_eq!(all.blocks.len(), 2);
        assert_eq!(all.components.len(), 2);
        assert_eq!(all.nets.len(), 2);
        assert_eq!(all.review_pins.len(), 2);
        let u1 = &all.components[0].units[0];
        assert_eq!(u1.connected_pins, 2);
        assert_eq!(u1.floating_pins, 2);
        assert_eq!(u1.no_connect_pins, 2);
        let child_blk = all.blocks.iter().find(|b| b.name == "B_CHILD").unwrap();
        assert_eq!(child_blk.units, vec!["U2.1"]);

        // Review pin search filters (id, owner, author, body)
        for needle in ["rp_unique_1", "OWN_X", "AUTH_Y", "BODY_Z"] {
            let d = build_describe(&circuit, Some(needle));
            assert_eq!(d.review_pins.len(), 1, "review_pin needle={needle}");
        }

        // Block search filters (name, parent_block, description, assigned unit)
        assert_eq!(
            build_describe(&circuit, Some("desc_parent")).blocks.len(),
            1
        );
        assert_eq!(build_describe(&circuit, Some("B_PARENT")).blocks.len(), 2);
        assert_eq!(build_describe(&circuit, Some("U2.1")).blocks.len(), 1);

        // Component search filters (id, refdes, value, symbol_id, assembly_bucket, footprint, sourcing, unit block)
        for needle in [
            "c_u2",
            "U2",
            "VAL_UNIQUE",
            "Sym:UniqueSym",
            "extended_smd",
            "FP_UNIQUE",
            "LCSC_UNIQUE",
            "B_CHILD",
        ] {
            let d = build_describe(&circuit, Some(needle));
            assert_eq!(d.components.len(), 1, "component needle={needle}");
            assert_eq!(d.components[0].refdes, "U2", "component needle={needle}");
        }

        // Net search filters (name, net_class, connected pin)
        for needle in ["NET_A", "CLASS_ALPHA", "U1.1"] {
            let d = build_describe(&circuit, Some(needle));
            assert_eq!(d.nets.len(), 1, "net needle={needle}");
            assert_eq!(d.nets[0].name, "NET_A", "net needle={needle}");
        }

        // Non-matching needle returns empty across all collections (kills sourcing_matches -> true)
        let none = build_describe(&circuit, Some("NOMATCH_ZZZ"));
        assert_eq!(none.blocks.len(), 0);
        assert_eq!(none.components.len(), 0);
        assert_eq!(none.nets.len(), 0);
        assert_eq!(none.review_pins.len(), 0);
    }

    #[test]
    fn headless_engine_returns_non_fatal_gui_not_running_for_viewport_requests() {
        use crate::protocol::ViewportStatus;

        let mut circuit = Circuit::new("headless_vp");
        circuit.revision = 7;

        let s = execute(
            &mut circuit,
            Request::ViewportState,
            ExecutionMode::Headless,
        );
        assert!(s.ok);
        assert_eq!(s.meta.mode, ExecutionMode::Headless);
        assert_eq!(s.meta.revision, 7);
        assert!(!s.meta.dirty);
        assert!(matches!(
            s.data.as_ref(),
            Some(ResponseData::ViewportState(vs)) if vs.status == ViewportStatus::GuiNotRunning
        ));

        let f = execute(
            &mut circuit,
            Request::ViewportFocus {
                target: "U1".to_owned(),
            },
            ExecutionMode::Headless,
        );
        assert!(f.ok);
        assert_eq!(f.meta.revision, 7);
        assert!(matches!(
            f.data,
            Some(ResponseData::ViewportFocus(ViewportFocusResult {
                status: ViewportStatus::GuiNotRunning,
                ..
            }))
        ));

        let h = execute(
            &mut circuit,
            Request::ViewportHighlight {
                targets: vec!["U1".to_owned()],
                clear: false,
            },
            ExecutionMode::Headless,
        );
        assert!(h.ok);
        assert_eq!(h.meta.revision, 7);
        assert!(matches!(
            h.data,
            Some(ResponseData::ViewportHighlight(ViewportHighlightResult {
                status: ViewportStatus::GuiNotRunning,
                cleared: false,
                ..
            }))
        ));
    }

    #[test]
    fn execute_with_projection_sync_error_sets_dirty_only_in_ipc_mode() {
        for (mode, expected_dirty) in [(ExecutionMode::Ipc, true), (ExecutionMode::Headless, false)]
        {
            let mut circuit = Circuit::new("dup_sync");
            // Duplicate block names violate SQLite's UNIQUE constraint during projection.sync().
            circuit.blocks.push(Block::new("DUP", None, None));
            circuit.blocks.push(Block::new("DUP", None, None));
            let mut symbols = SymbolLibrary::new();
            let mut projection = CircuitProjection::new().unwrap();

            let resp = execute_with_projection(
                &mut circuit,
                &mut symbols,
                &mut projection,
                Request::Batch {
                    expected_revision: Some(0),
                    ops: vec![],
                    save: false,
                },
                mode,
            );
            assert!(!resp.ok, "projection sync failure should return !ok");
            assert_eq!(resp.meta.mode, mode);
            assert_eq!(resp.meta.revision, 1);
            assert_eq!(
                resp.meta.dirty, expected_dirty,
                "dirty flag should match mode={mode:?}"
            );
        }
    }
}
