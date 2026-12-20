//! BAML-style output formatting for `human` / `agent` presets and `text` / `json` / `jsonl` formats.

use std::fmt::Write as _;

use anyhow::Result;
use netloom_core::erc::{ErcReport, ErcSeverity};
use netloom_core::model::PowerRailDrive;
use netloom_core::model::{ReviewPin, ReviewTarget};
use netloom_core::protocol::{
    DescribeResult, ExportResult, InitResult, PartsDatasheetResult, PartsSearchResult, QueryResult,
    QueryValue, Response, ResponseData, ViewportFocusResult, ViewportHighlightResult,
    ViewportStateResult, ViewportStatus,
};
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::cli::{OutputFormat, ResolvedPreset};

/// Formats a `Response` according to the requested `OutputFormat` and `ResolvedPreset`.
pub fn format_response(
    response: &Response,
    preset: ResolvedPreset,
    format: OutputFormat,
) -> Result<String> {
    match format {
        OutputFormat::Json => match preset {
            ResolvedPreset::Human => Ok(serde_json::to_string_pretty(response)?),
            ResolvedPreset::Agent => Ok(serde_json::to_string(response)?),
        },
        OutputFormat::Jsonl => format_jsonl(response),
        OutputFormat::Text => Ok(format_text(response, preset)),
    }
}

fn format_jsonl(response: &Response) -> Result<String> {
    let mut lines = Vec::new();
    lines.push(serde_json::to_string(&json!({
        "kind": "meta",
        "ok": response.ok,
        "meta": response.meta,
    }))?);

    if let Some(err) = &response.error {
        lines.push(serde_json::to_string(&json!({
            "kind": "error",
            "error": err,
        }))?);
    }

    if let Some(data) = &response.data {
        append_jsonl_data(&mut lines, data)?;
    }

    Ok(lines.join("\n"))
}

#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn append_jsonl_data(lines: &mut Vec<String>, data: &ResponseData) -> Result<()> {
    match data {
        ResponseData::Init(init) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "init",
                "data": init,
            }))?);
        }
        ResponseData::Batch(batch) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "batch",
                "data": batch,
            }))?);
        }
        ResponseData::Describe(desc) => append_jsonl_describe(lines, desc)?,
        ResponseData::Query(query) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "query",
                "columns": query.columns,
                "row_count": query.row_count,
            }))?);
            let col_keys = deduplicate_column_names(&query.columns);
            for row in &query.rows {
                let mut obj = serde_json::Map::with_capacity(col_keys.len());
                for (key, val) in col_keys.iter().zip(row.iter()) {
                    obj.insert(key.clone(), serde_json::to_value(val)?);
                }
                lines.push(serde_json::to_string(&json!({
                    "kind": "row",
                    "data": obj,
                }))?);
            }
        }
        ResponseData::Check(report) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "check",
                "passed": report.passed,
                "error_count": report.error_count,
                "warning_count": report.warning_count,
                "waived_count": report.waived_count,
            }))?);
            for diag in &report.diagnostics {
                lines.push(serde_json::to_string(&json!({
                    "kind": "diagnostic",
                    "data": diag,
                }))?);
            }
        }
        ResponseData::ReviewPin(pin) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "review_pin",
                "data": pin,
            }))?);
        }
        ResponseData::SymbolRefresh(report) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "symbol_refresh",
                "data": report,
            }))?);
        }
        ResponseData::PartsSearch(search) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "parts_search",
                "query": search.query,
                "provider": search.provider,
                "basic_only": search.basic_only,
                "limit": search.limit,
                "match_count": search.matches.len(),
            }))?);
            for part in &search.matches {
                lines.push(serde_json::to_string(&json!({
                    "kind": "part",
                    "data": part,
                }))?);
            }
        }
        ResponseData::PartsDatasheet(ds) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "parts_datasheet",
                "data": ds,
            }))?);
        }
        ResponseData::Save(save) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "save",
                "data": save,
            }))?);
        }
        ResponseData::Export(export) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "export",
                "out_dir": export.out_dir,
                "artifact_count": export.artifacts.len(),
                "netlist_components": export.netlist_components,
                "netlist_nets": export.netlist_nets,
                "schematic_units": export.schematic_units,
                "schematic_pwr_flags": export.schematic_pwr_flags,
                "schematic_no_connects": export.schematic_no_connects,
                "bom_rows": export.bom_rows,
                "bom_placements": export.bom_placements,
            }))?);
            for artifact in &export.artifacts {
                lines.push(serde_json::to_string(&json!({
                    "kind": "artifact",
                    "data": artifact,
                }))?);
            }
        }
        ResponseData::ViewportState(state) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "viewport_state",
                "data": state,
            }))?);
        }
        ResponseData::ViewportFocus(focus) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "viewport_focus",
                "data": focus,
            }))?);
        }
        ResponseData::ViewportHighlight(highlight) => {
            lines.push(serde_json::to_string(&json!({
                "kind": "viewport_highlight",
                "data": highlight,
            }))?);
        }
    }
    Ok(())
}

fn append_jsonl_describe(lines: &mut Vec<String>, desc: &DescribeResult) -> Result<()> {
    lines.push(serde_json::to_string(&json!({
        "kind": "summary",
        "circuit_name": desc.circuit_name,
        "revision": desc.revision,
        "search": desc.search,
        "summary": desc.summary,
    }))?);
    for b in &desc.blocks {
        lines.push(serde_json::to_string(
            &json!({ "kind": "block", "data": b }),
        )?);
    }
    for c in &desc.components {
        lines.push(serde_json::to_string(
            &json!({ "kind": "component", "data": c }),
        )?);
    }
    for n in &desc.nets {
        lines.push(serde_json::to_string(&json!({ "kind": "net", "data": n }))?);
    }
    for rp in &desc.review_pins {
        lines.push(serde_json::to_string(
            &json!({ "kind": "review_pin", "data": rp }),
        )?);
    }
    Ok(())
}

fn format_text(response: &Response, preset: ResolvedPreset) -> String {
    if !response.ok {
        let Some(err) = &response.error else {
            return "error: unknown failure".to_owned();
        };
        return match preset {
            ResolvedPreset::Human => format!(
                "Error [{:?}] (rev {}): {}",
                err.code, response.meta.revision, err.message
            ),
            ResolvedPreset::Agent => format!(
                "error code={:?} rev={} message={}",
                err.code, response.meta.revision, err.message
            ),
        };
    }

    match &response.data {
        Some(ResponseData::Init(init)) => match preset {
            ResolvedPreset::Human => format_init_human(init),
            ResolvedPreset::Agent => format_init_agent(init),
        },
        Some(ResponseData::Batch(batch)) => match preset {
            ResolvedPreset::Human => format!(
                "Applied {} op(s) cleanly (revision {}, mode {:?}).",
                batch.applied_ops, batch.revision, response.meta.mode
            ),
            ResolvedPreset::Agent => format!(
                "ok applied_ops={} rev={} dirty={}",
                batch.applied_ops, batch.revision, response.meta.dirty
            ),
        },
        Some(ResponseData::Describe(desc)) => match preset {
            ResolvedPreset::Human => format_describe_human(desc),
            ResolvedPreset::Agent => format_describe_agent(desc),
        },
        Some(ResponseData::Query(query)) => match preset {
            ResolvedPreset::Human => format_query_human(query),
            ResolvedPreset::Agent => format_query_agent(query),
        },
        Some(ResponseData::Check(report)) => match preset {
            ResolvedPreset::Human => format_check_human(report),
            ResolvedPreset::Agent => format_check_agent(report),
        },
        Some(ResponseData::ReviewPin(pin)) => match preset {
            ResolvedPreset::Human => format_review_pin_human(pin),
            ResolvedPreset::Agent => format_review_pin_agent(pin),
        },
        Some(ResponseData::SymbolRefresh(report)) => match preset {
            ResolvedPreset::Human => format_symbol_refresh_human(report),
            ResolvedPreset::Agent => format_symbol_refresh_agent(report),
        },
        Some(ResponseData::PartsSearch(search)) => match preset {
            ResolvedPreset::Human => format_parts_search_human(search),
            ResolvedPreset::Agent => format_parts_search_agent(search),
        },
        Some(ResponseData::PartsDatasheet(ds)) => match preset {
            ResolvedPreset::Human => format_parts_datasheet_human(ds),
            ResolvedPreset::Agent => format_parts_datasheet_agent(ds),
        },
        Some(ResponseData::Save(save)) => match preset {
            ResolvedPreset::Human => {
                if save.saved {
                    format!(
                        "Saved {} (rev {}).",
                        save.saved_files.join(" & "),
                        response.meta.revision
                    )
                } else {
                    format!("Already saved (rev {}).", response.meta.revision)
                }
            }
            ResolvedPreset::Agent => format!(
                "ok saved={} already_saved={} rev={} dirty={} files=[{}]",
                save.saved,
                save.already_saved,
                response.meta.revision,
                response.meta.dirty,
                save.saved_files.join(",")
            ),
        },
        Some(ResponseData::Export(export)) => match preset {
            ResolvedPreset::Human => format_export_human(export),
            ResolvedPreset::Agent => format_export_agent(export),
        },
        Some(ResponseData::ViewportState(state)) => match preset {
            ResolvedPreset::Human => format_viewport_state_human(state),
            ResolvedPreset::Agent => format_viewport_state_agent(state),
        },
        Some(ResponseData::ViewportFocus(focus)) => match preset {
            ResolvedPreset::Human => format_viewport_focus_human(focus),
            ResolvedPreset::Agent => format_viewport_focus_agent(focus),
        },
        Some(ResponseData::ViewportHighlight(highlight)) => match preset {
            ResolvedPreset::Human => format_viewport_highlight_human(highlight),
            ResolvedPreset::Agent => format_viewport_highlight_agent(highlight),
        },
        None => "ok".to_owned(),
    }
}

fn format_describe_human(desc: &DescribeResult) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Circuit: {} (rev {})",
        desc.circuit_name, desc.revision
    );
    if let Some(search) = &desc.search {
        let _ = writeln!(out, "Filter:  \"{search}\"");
    }
    let _ = writeln!(
        out,
        "Totals:  {} blocks, {} components ({} units, {} pins), {} nets ({} power rails), {} review pins",
        desc.summary.blocks,
        desc.summary.components,
        desc.summary.units,
        desc.summary.pins,
        desc.summary.nets,
        desc.summary.power_rails,
        desc.summary.review_pins,
    );

    if !desc.blocks.is_empty() {
        let _ = writeln!(out, "\nBlocks ({}):", desc.blocks.len());
        for b in &desc.blocks {
            let parent = b
                .parent_block
                .as_deref()
                .map_or(String::new(), |p| format!(" (parent: {p})"));
            let units = if b.units.is_empty() {
                "-".to_owned()
            } else {
                b.units.join(", ")
            };
            let _ = writeln!(out, "  - {}{} [{}]: units={}", b.name, parent, b.id, units);
        }
    }

    if !desc.components.is_empty() {
        let _ = writeln!(out, "\nComponents ({}):", desc.components.len());
        for c in &desc.components {
            let fp = c.footprint.as_deref().unwrap_or("-");
            let _ = writeln!(
                out,
                "  - {} ({}) [{}] | {} | {} | fp={}",
                c.refdes,
                c.value,
                c.id,
                c.symbol_id,
                c.assembly_bucket.as_str(),
                fp
            );
            let mut src_parts = Vec::new();
            if let Some(lcsc) = &c.sourcing.lcsc {
                src_parts.push(format!("LCSC={lcsc}"));
            }
            if let Some(vendor) = &c.sourcing.vendor {
                src_parts.push(format!("vendor={vendor}"));
            }
            if let Some(sku) = &c.sourcing.vendor_sku {
                src_parts.push(format!("sku={sku}"));
            }
            if let Some(mpn) = &c.sourcing.mpn {
                src_parts.push(format!("MPN={mpn}"));
            }
            if !src_parts.is_empty() {
                let _ = writeln!(out, "      sourcing: {}", src_parts.join(", "));
            }
            for u in &c.units {
                let blk = u.block.as_deref().unwrap_or("unassigned");
                let _ = writeln!(
                    out,
                    "      unit {}: block={}, pins={}/{} connected ({} floating, {} nc)",
                    u.unit_number,
                    blk,
                    u.connected_pins,
                    u.pin_count,
                    u.floating_pins,
                    u.no_connect_pins
                );
            }
        }
    }

    if !desc.nets.is_empty() {
        let _ = writeln!(out, "\nNets ({}):", desc.nets.len());
        for n in &desc.nets {
            let rail = match n.power_rail {
                Some(pr) if pr.drive == PowerRailDrive::External => " [power_rail:external]",
                Some(_) => " [power_rail]",
                None => "",
            };
            let pins = if n.pins.is_empty() {
                "-".to_owned()
            } else {
                n.pins.join(", ")
            };
            let _ = writeln!(out, "  - {}{} [{}]: {}", n.name, rail, n.id, pins);
        }
    }

    if !desc.review_pins.is_empty() {
        write_describe_review_pins_human(&mut out, &desc.review_pins);
    }

    out.trim_end().to_owned()
}

fn write_describe_review_pins_human(out: &mut String, review_pins: &[ReviewPin]) {
    let _ = writeln!(out, "\nReview Pins ({}):", review_pins.len());
    for rp in review_pins {
        let status = if rp.resolved { "resolved" } else { "open" };
        let orphan = if rp.orphaned { ", orphaned" } else { "" };
        let _ = writeln!(
            out,
            "  - {} [{}] ({status}{orphan}, {} message(s))",
            rp.id,
            format_review_target(&rp.target),
            rp.messages.len()
        );
    }
}

fn format_describe_agent(desc: &DescribeResult) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "circuit={} rev={} blocks={} components={} units={} pins={} nets={} power_rails={}",
        desc.circuit_name,
        desc.revision,
        desc.summary.blocks,
        desc.summary.components,
        desc.summary.units,
        desc.summary.pins,
        desc.summary.nets,
        desc.summary.power_rails,
    );
    if let Some(search) = &desc.search {
        let _ = write!(out, " search={search}");
    }
    out.push('\n');

    for b in &desc.blocks {
        let _ = write!(out, "block {} id={}", b.name, b.id);
        if let Some(parent) = &b.parent_block {
            let _ = write!(out, " parent={parent}");
        }
        let _ = writeln!(out, " units=[{}]", b.units.join(","));
    }

    for c in &desc.components {
        let _ = write!(
            out,
            "component {} id={} value={} symbol={} bucket={}",
            c.refdes,
            c.id,
            c.value,
            c.symbol_id,
            c.assembly_bucket.as_str()
        );
        if let Some(fp) = &c.footprint {
            let _ = write!(out, " fp={fp}");
        }
        if let Some(lcsc) = &c.sourcing.lcsc {
            let _ = write!(out, " lcsc={lcsc}");
        }
        if let Some(vendor) = &c.sourcing.vendor {
            let _ = write!(out, " vendor={vendor}");
        }
        if let Some(sku) = &c.sourcing.vendor_sku {
            let _ = write!(out, " sku={sku}");
        }
        let unit_tags: Vec<String> = c
            .units
            .iter()
            .map(|u| {
                let blk = u.block.as_deref().unwrap_or("-");
                format!(
                    "{}@{}({}/{})",
                    u.unit_number, blk, u.connected_pins, u.pin_count
                )
            })
            .collect();
        let _ = writeln!(out, " units=[{}]", unit_tags.join(","));
    }

    for n in &desc.nets {
        let _ = write!(out, "net {} id={}", n.name, n.id);
        if let Some(pr) = n.power_rail {
            let mode = match pr.drive {
                netloom_core::model::PowerRailDrive::External => "ext",
                netloom_core::model::PowerRailDrive::Internal => "int",
            };
            let _ = write!(out, " rail={mode}");
        }
        let _ = writeln!(out, " pins=[{}]", n.pins.join(","));
    }

    for rp in &desc.review_pins {
        let _ = writeln!(
            out,
            "review_pin {} target={} resolved={} orphaned={} messages={}",
            rp.id,
            format_review_target(&rp.target),
            rp.resolved,
            rp.orphaned,
            rp.messages.len()
        );
    }

    out.trim_end().to_owned()
}

fn push_padded_cell(out: &mut String, text: &str, col_width: usize) {
    out.push_str(text);
    let pad = col_width.saturating_sub(UnicodeWidthStr::width(text));
    for _ in 0..pad {
        out.push(' ');
    }
}

fn format_query_human(query: &QueryResult) -> String {
    let formatted_rows: Vec<Vec<String>> = query
        .rows
        .iter()
        .map(|row| row.iter().map(format_cell_human).collect())
        .collect();

    let max_row_len = formatted_rows.iter().map(Vec::len).max().unwrap_or(0);
    let col_count = query.columns.len().max(max_row_len);
    if col_count == 0 {
        return "(0 rows)".to_owned();
    }

    let mut widths: Vec<usize> = (0..col_count)
        .map(|idx| {
            query
                .columns
                .get(idx)
                .map_or(0, |col| UnicodeWidthStr::width(col.as_str()))
        })
        .collect();
    for row in &formatted_rows {
        for (idx, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(idx) {
                *w = (*w).max(UnicodeWidthStr::width(cell.as_str()));
            }
        }
    }

    let mut out = String::new();
    for (idx, &width) in widths.iter().enumerate() {
        if idx > 0 {
            out.push_str(" | ");
        }
        let col = query.columns.get(idx).map_or("", String::as_str);
        push_padded_cell(&mut out, col, width);
    }
    out.push('\n');

    for (idx, &width) in widths.iter().enumerate() {
        if idx > 0 {
            out.push_str("-+-");
        }
        for _ in 0..width {
            out.push('-');
        }
    }
    out.push('\n');

    for row in &formatted_rows {
        for (idx, &width) in widths.iter().enumerate() {
            if idx > 0 {
                out.push_str(" | ");
            }
            let cell = row.get(idx).map_or("", String::as_str);
            push_padded_cell(&mut out, cell, width);
        }
        out.push('\n');
    }

    let noun = if query.row_count == 1 { "row" } else { "rows" };
    let _ = write!(out, "({} {noun})", query.row_count);
    out
}

fn format_query_agent(query: &QueryResult) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "rows={} columns=[{}]",
        query.row_count,
        query.columns.join(",")
    );
    for row in &query.rows {
        out.push('\n');
        for (idx, val) in row.iter().enumerate() {
            if idx > 0 {
                out.push('\t');
            }
            out.push_str(&format_cell_agent(val));
        }
    }
    out
}

fn sanitize_human_cell_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' => out.push(' '),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other if other.is_control() => {
                for escaped in other.escape_default() {
                    out.push(escaped);
                }
            }
            other => out.push(other),
        }
    }
    out
}

const MAX_TEXT_SYMBOL_DIAGNOSTICS: usize = 20;

fn escape_agent_quoted(s: &str) -> String {
    sanitize_human_cell_text(s)
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn format_symbol_refresh_human(report: &netloom_core::symbol::SymbolRefreshReport) -> String {
    let mut out = format!(
        "Refreshed symbol lockfile: {} total locked ({} refreshed, {} custom materialized, {} preserved).",
        report.total_locked,
        report.refreshed.len(),
        report.materialized_custom.len(),
        report.preserved.len()
    );
    if report.diagnostics.is_empty() {
        return out;
    }
    let _ = writeln!(out, "\nDiagnostics ({}):", report.diagnostics.len());
    for diag in report.diagnostics.iter().take(MAX_TEXT_SYMBOL_DIAGNOSTICS) {
        let _ = writeln!(
            out,
            "- [{}] {} ({}): {}",
            diag.kind.as_str(),
            sanitize_human_cell_text(&diag.symbol_id),
            sanitize_human_cell_text(&diag.source_file),
            sanitize_human_cell_text(&diag.message)
        );
    }
    if report.diagnostics.len() > MAX_TEXT_SYMBOL_DIAGNOSTICS {
        let remaining = report.diagnostics.len() - MAX_TEXT_SYMBOL_DIAGNOSTICS;
        let _ = writeln!(
            out,
            "... and {remaining} more diagnostics (use --format jsonl for full list)"
        );
    }
    out.trim_end().to_owned()
}

fn format_symbol_refresh_agent(report: &netloom_core::symbol::SymbolRefreshReport) -> String {
    let mut out = format!(
        "ok total_locked={} refreshed={} custom={} preserved={}",
        report.total_locked,
        report.refreshed.len(),
        report.materialized_custom.len(),
        report.preserved.len()
    );
    if report.diagnostics.is_empty() {
        return out;
    }
    let _ = writeln!(out, " diagnostics={}", report.diagnostics.len());
    for diag in report.diagnostics.iter().take(MAX_TEXT_SYMBOL_DIAGNOSTICS) {
        let _ = writeln!(
            out,
            "diagnostic kind={} symbol=\"{}\" source=\"{}\" message={}",
            diag.kind.as_str(),
            escape_agent_quoted(&diag.symbol_id),
            escape_agent_quoted(&diag.source_file),
            sanitize_human_cell_text(&diag.message)
        );
    }
    if report.diagnostics.len() > MAX_TEXT_SYMBOL_DIAGNOSTICS {
        let remaining = report.diagnostics.len() - MAX_TEXT_SYMBOL_DIAGNOSTICS;
        let _ = writeln!(
            out,
            "... and {remaining} more diagnostics (use --format jsonl for full list)"
        );
    }
    out.trim_end().to_owned()
}

fn format_cell_human(val: &QueryValue) -> String {
    match val {
        QueryValue::Null => "NULL".to_owned(),
        QueryValue::Integer(i) => i.to_string(),
        QueryValue::Real(f) => f.to_string(),
        QueryValue::Text(s) => sanitize_human_cell_text(s),
        QueryValue::Blob(bytes) => format!("<{} bytes>", bytes.len()),
    }
}

fn format_cell_agent(val: &QueryValue) -> String {
    match val {
        QueryValue::Null => "null".to_owned(),
        QueryValue::Integer(i) => i.to_string(),
        QueryValue::Real(f) => f.to_string(),
        QueryValue::Text(s) => s.replace('\t', " ").replace('\n', "\\n"),
        QueryValue::Blob(bytes) => format!("<{}B>", bytes.len()),
    }
}

fn deduplicate_column_names(columns: &[String]) -> Vec<String> {
    let mut counts = std::collections::HashMap::<&str, usize>::new();
    let mut keys = Vec::with_capacity(columns.len());
    for col in columns {
        let count = counts.entry(col.as_str()).or_insert(0);
        *count += 1;
        if *count == 1 {
            keys.push(col.clone());
        } else {
            keys.push(format!("{col}_{count}"));
        }
    }
    keys
}

fn format_parts_search_human(search: &PartsSearchResult) -> String {
    let mut out = String::new();
    let filter_note = if search.basic_only {
        ", basic-only"
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "Parts search: \"{}\" (provider: {}, limit: {}{}) — {} match(es)",
        search.query,
        search.provider,
        search.limit,
        filter_note,
        search.matches.len()
    );
    if search.matches.is_empty() {
        out.push_str("(no matching parts)");
        return out;
    }

    for part in &search.matches {
        let mpn = part.mpn.as_deref().unwrap_or("-");
        let mfr = part.manufacturer.as_deref().unwrap_or("-");
        let pkg = part.package.as_deref().unwrap_or("-");
        let price = part
            .unit_price_usd
            .map_or_else(|| "-".to_owned(), |p| format!("${p:.4}"));
        let _ = writeln!(
            out,
            "  - {} | {} | {} | {} | {} | stock={} | price={}",
            part.lcsc,
            mpn,
            mfr,
            pkg,
            part.library_class.as_str(),
            part.stock,
            price
        );
        if let Some(ds) = &part.datasheet_url {
            let _ = writeln!(out, "      datasheet: {ds}");
        }
        if let Some(desc) = &part.description {
            let _ = writeln!(out, "      desc: {desc}");
        }
    }

    out.trim_end().to_owned()
}

fn format_parts_search_agent(search: &PartsSearchResult) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "query={} provider={} matches={} basic_only={} limit={}",
        search.query,
        search.provider,
        search.matches.len(),
        search.basic_only,
        search.limit
    );
    for part in &search.matches {
        out.push('\n');
        let mpn = part.mpn.as_deref().unwrap_or("-");
        let mfr = part.manufacturer.as_deref().unwrap_or("-");
        let pkg = part.package.as_deref().unwrap_or("-");
        let price = part
            .unit_price_usd
            .map_or_else(|| "-".to_owned(), |p| format!("{p:.4}"));
        let ds = part.datasheet_url.as_deref().unwrap_or("-");
        let _ = write!(
            out,
            "part {} mpn={} mfr={} pkg={} tier={} bucket={} stock={} usd={} datasheet={}",
            part.lcsc,
            mpn,
            mfr,
            pkg,
            part.library_class.as_str(),
            part.assembly_bucket.as_str(),
            part.stock,
            price,
            ds
        );
    }
    out
}

fn format_parts_datasheet_human(ds: &PartsDatasheetResult) -> String {
    let status = if ds.cached {
        "Reused cached datasheet"
    } else {
        "Downloaded datasheet"
    };
    match &ds.datasheet_url {
        Some(url) => format!(
            "{status} for {}: {}\n  source: {url}",
            ds.lcsc, ds.datasheet_path
        ),
        None => format!("{status} for {}: {}", ds.lcsc, ds.datasheet_path),
    }
}

fn format_parts_datasheet_agent(ds: &PartsDatasheetResult) -> String {
    let url = ds.datasheet_url.as_deref().unwrap_or("-");
    format!(
        "ok lcsc={} datasheet_path={} datasheet_url={} cached={}",
        ds.lcsc, ds.datasheet_path, url, ds.cached
    )
}

fn format_check_human(report: &ErcReport) -> String {
    let mut out = String::new();
    let status = if report.passed { "PASSED" } else { "FAILED" };
    let _ = writeln!(
        out,
        "ERC: {status} ({} error(s), {} warning(s), {} waived)",
        report.error_count, report.warning_count, report.waived_count
    );
    for diag in &report.diagnostics {
        if diag.waived {
            let wvr_id = diag.waiver_id.as_deref().unwrap_or("-");
            let rationale = diag.waiver_rationale.as_deref().unwrap_or("-");
            let _ = writeln!(
                out,
                "  [WAIVED] {} @ {} ({wvr_id}): {} — rationale: {rationale}",
                diag.rule.as_str(),
                diag.target,
                diag.message
            );
        } else {
            let tag = match diag.severity {
                ErcSeverity::Error => "ERROR",
                ErcSeverity::Warning => "WARN",
            };
            let _ = writeln!(
                out,
                "  [{tag}] {} @ {}: {}",
                diag.rule.as_str(),
                diag.target,
                diag.message
            );
        }
    }
    out.trim_end().to_owned()
}

fn format_check_agent(report: &ErcReport) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "erc passed={} errors={} warnings={} waived={}",
        report.passed, report.error_count, report.warning_count, report.waived_count
    );
    for diag in &report.diagnostics {
        out.push('\n');
        let _ = write!(
            out,
            "diag severity={} rule={} target={} waived={} msg={}",
            diag.severity.as_str(),
            diag.rule.as_str(),
            diag.target,
            diag.waived,
            diag.message
        );
        if let Some(wvr_id) = &diag.waiver_id {
            let _ = write!(out, " waiver_id={wvr_id}");
        }
        if let Some(rationale) = &diag.waiver_rationale {
            let _ = write!(out, " rationale={rationale}");
        }
    }
    out
}

fn format_review_pin_human(pin: &ReviewPin) -> String {
    let mut out = String::new();
    let status = if pin.resolved { "resolved" } else { "open" };
    let orphan = if pin.orphaned { ", orphaned" } else { "" };
    let _ = writeln!(
        out,
        "Review Pin {} ({}, {status}{orphan})",
        pin.id,
        format_review_target(&pin.target)
    );
    if let Some(owner) = &pin.owner {
        let _ = writeln!(out, "  owner: {owner}");
    }
    for msg in &pin.messages {
        let _ = writeln!(out, "  - {}: {}", msg.author, msg.body);
    }
    out.trim_end().to_owned()
}

fn format_review_pin_agent(pin: &ReviewPin) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "review_pin {} target={} resolved={} orphaned={} messages={}",
        pin.id,
        format_review_target(&pin.target),
        pin.resolved,
        pin.orphaned,
        pin.messages.len()
    );
    if let Some(owner) = &pin.owner {
        let _ = write!(out, " owner={owner}");
    }
    for msg in &pin.messages {
        out.push('\n');
        let _ = write!(out, "msg author={} body={}", msg.author, msg.body);
    }
    out
}

fn format_review_target(target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Circuit => "circuit".to_owned(),
        ReviewTarget::Block { id } => format!("block:{id}"),
        ReviewTarget::Component { id } => format!("component:{id}"),
        ReviewTarget::Unit { id } => format!("unit:{id}"),
        ReviewTarget::Pin {
            component_id,
            pin_number,
        } => format!("pin:{component_id}.{pin_number}"),
        ReviewTarget::Net { id } => format!("net:{id}"),
    }
}

fn format_viewport_state_human(state: &ViewportStateResult) -> String {
    if state.status == ViewportStatus::GuiNotRunning {
        return "Viewport unavailable (gui_not_running).".to_owned();
    }
    let mut out = String::from("Viewport: live\n");
    if let Some(comp) = &state.selected_component {
        let _ = writeln!(
            out,
            "  Component:   {} ({}) [{}]",
            comp.refdes, comp.value, comp.id
        );
    }
    if !state.selected_units.is_empty() {
        let units: Vec<String> = state
            .selected_units
            .iter()
            .map(|u| format!("{} [{}]", u.display_refdes, u.id))
            .collect();
        let _ = writeln!(out, "  Units:       {}", units.join(", "));
    }
    if let Some(pin) = &state.selected_pin {
        let net = pin.net.as_deref().unwrap_or("unconnected");
        let _ = writeln!(
            out,
            "  Pin:         {}.{} ({}) -> {net}",
            pin.refdes, pin.pin_number, pin.pin_name
        );
    }
    if let Some(net) = &state.illuminated_net {
        let _ = writeln!(out, "  Illuminated: Net {net}");
    }
    if !state.highlighted_targets.is_empty() {
        let targets: Vec<String> = state
            .highlighted_targets
            .iter()
            .map(|t| format!("{}:{}", t.kind.as_str(), t.label))
            .collect();
        let _ = writeln!(out, "  Highlights:  {}", targets.join(", "));
    }
    if let Some(block) = &state.active_block {
        let _ = writeln!(out, "  Block:       {} [{}]", block.name, block.id);
    }
    if let Some(drawer) = state.active_drawer {
        let _ = writeln!(out, "  Drawer:      {}", drawer.as_str());
    }
    if let Some(pin) = &state.open_review_pin {
        let _ = writeln!(
            out,
            "  Review Pin:  {} ({})",
            pin.id,
            format_review_target(&pin.target)
        );
    }
    if let Some(cam) = state.camera {
        let _ = writeln!(
            out,
            "  Camera:      x=[{:.2}..{:.2}] y=[{:.2}..{:.2}] zoom={:.2}",
            cam.min_x, cam.max_x, cam.min_y, cam.max_y, cam.zoom
        );
    }
    out.trim_end().to_owned()
}

fn format_viewport_state_agent(state: &ViewportStateResult) -> String {
    if state.status == ViewportStatus::GuiNotRunning {
        return "status=gui_not_running".to_owned();
    }
    let mut parts = vec!["status=ok".to_owned()];
    if let Some(comp) = &state.selected_component {
        parts.push(format!("component={}:{}", comp.refdes, comp.id));
    }
    if !state.selected_units.is_empty() {
        let units: Vec<String> = state
            .selected_units
            .iter()
            .map(|u| format!("{}:{}", u.display_refdes, u.id))
            .collect();
        parts.push(format!("units=[{}]", units.join(",")));
    }
    if let Some(pin) = &state.selected_pin {
        let net = pin.net.as_deref().unwrap_or("-");
        parts.push(format!("pin={}.{}@{net}", pin.refdes, pin.pin_number));
    }
    if let Some(net) = &state.illuminated_net {
        parts.push(format!("illuminated_net={net}"));
    }
    if !state.highlighted_targets.is_empty() {
        let targets: Vec<String> = state
            .highlighted_targets
            .iter()
            .map(|t| format!("{}:{}", t.kind.as_str(), t.label))
            .collect();
        parts.push(format!("highlighted=[{}]", targets.join(",")));
    }
    if let Some(block) = &state.active_block {
        parts.push(format!("block={}", block.name));
    }
    if let Some(drawer) = state.active_drawer {
        parts.push(format!("drawer={}", drawer.as_str()));
    }
    if let Some(pin) = &state.open_review_pin {
        parts.push(format!("review_pin={}", pin.id));
    }
    if let Some(cam) = state.camera {
        parts.push(format!(
            "camera={:.2},{:.2},{:.2},{:.2}@{:.2}",
            cam.min_x, cam.min_y, cam.max_x, cam.max_y, cam.zoom
        ));
    }
    parts.join(" ")
}

fn format_viewport_focus_human(focus: &ViewportFocusResult) -> String {
    if focus.status == ViewportStatus::GuiNotRunning {
        return "Viewport unavailable (gui_not_running).".to_owned();
    }
    let target = focus.target.as_ref().map_or_else(
        || "target".to_owned(),
        |t| format!("{} {} [{}]", t.kind.as_str(), t.label, t.id),
    );
    match focus.camera {
        Some(cam) => format!(
            "Focused {target} (x=[{:.2}..{:.2}] y=[{:.2}..{:.2}] zoom={:.2}).",
            cam.min_x, cam.max_x, cam.min_y, cam.max_y, cam.zoom
        ),
        None => format!("Focused {target}."),
    }
}

fn format_viewport_focus_agent(focus: &ViewportFocusResult) -> String {
    if focus.status == ViewportStatus::GuiNotRunning {
        return "status=gui_not_running".to_owned();
    }
    let mut parts = vec!["status=ok".to_owned()];
    if let Some(t) = &focus.target {
        parts.push(format!("target={}:{}", t.kind.as_str(), t.label));
        parts.push(format!("id={}", t.id));
    }
    if let Some(cam) = focus.camera {
        parts.push(format!(
            "camera={:.2},{:.2},{:.2},{:.2}@{:.2}",
            cam.min_x, cam.min_y, cam.max_x, cam.max_y, cam.zoom
        ));
    }
    parts.join(" ")
}

fn format_viewport_highlight_human(highlight: &ViewportHighlightResult) -> String {
    if highlight.status == ViewportStatus::GuiNotRunning {
        return "Viewport unavailable (gui_not_running).".to_owned();
    }
    if highlight.cleared {
        return "Cleared viewport highlights.".to_owned();
    }
    let labels: Vec<String> = highlight
        .targets
        .iter()
        .map(|t| format!("{} {}", t.kind.as_str(), t.label))
        .collect();
    format!(
        "Highlighted {} target(s): {}.",
        highlight.targets.len(),
        labels.join(", ")
    )
}

fn format_viewport_highlight_agent(highlight: &ViewportHighlightResult) -> String {
    if highlight.status == ViewportStatus::GuiNotRunning {
        return "status=gui_not_running".to_owned();
    }
    let targets: Vec<String> = highlight
        .targets
        .iter()
        .map(|t| format!("{}:{}", t.kind.as_str(), t.label))
        .collect();
    format!(
        "status=ok cleared={} targets=[{}]",
        highlight.cleared,
        targets.join(",")
    )
}

fn format_export_human(export: &ExportResult) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Exported {} artifact(s) to {}:",
        export.artifacts.len(),
        export.out_dir
    );
    for artifact in &export.artifacts {
        let _ = writeln!(
            out,
            "  - [{}] {} ({} bytes)",
            artifact.kind.as_str(),
            artifact.path,
            artifact.bytes
        );
    }
    if let (Some(comps), Some(nets)) = (export.netlist_components, export.netlist_nets) {
        let _ = writeln!(out, "Netlist: {comps} components, {nets} connected nets");
    }
    if let (Some(units), Some(flags), Some(ncs)) = (
        export.schematic_units,
        export.schematic_pwr_flags,
        export.schematic_no_connects,
    ) {
        let _ = writeln!(
            out,
            "Schematic: {units} units, {flags} PWR_FLAG(s), {ncs} no-connect(s)"
        );
    }
    if let (Some(rows), Some(placements)) = (export.bom_rows, export.bom_placements) {
        let _ = writeln!(
            out,
            "JLCPCB BOM: {rows} unique lines, {placements} SMD placements"
        );
    }
    out.trim_end().to_owned()
}

fn format_export_agent(export: &ExportResult) -> String {
    let paths: Vec<String> = export
        .artifacts
        .iter()
        .map(|a| format!("{}:{}", a.kind.as_str(), a.path))
        .collect();
    let mut out = format!(
        "ok out_dir={} artifacts=[{}]",
        export.out_dir,
        paths.join(",")
    );
    if let (Some(comps), Some(nets)) = (export.netlist_components, export.netlist_nets) {
        let _ = write!(out, " netlist_components={comps} netlist_nets={nets}");
    }
    if let (Some(units), Some(flags), Some(ncs)) = (
        export.schematic_units,
        export.schematic_pwr_flags,
        export.schematic_no_connects,
    ) {
        let _ = write!(
            out,
            " schematic_units={units} schematic_pwr_flags={flags} schematic_no_connects={ncs}"
        );
    }
    if let (Some(rows), Some(placements)) = (export.bom_rows, export.bom_placements) {
        let _ = write!(out, " bom_rows={rows} bom_placements={placements}");
    }
    out
}

fn format_init_human(init: &InitResult) -> String {
    let mut out = format!("Initialized {} (name: {}).", init.circuit_yaml, init.name);
    if init.created_symbols {
        let _ = write!(out, "\n  created: {}", init.symbols_kicad_sym);
    }
    if !init.adopted_siblings.is_empty() {
        let _ = write!(out, "\n  adopted: {}", init.adopted_siblings.join(", "));
    }
    out
}

fn format_init_agent(init: &InitResult) -> String {
    format!(
        "ok name={} circuit={} symbols={} created_symbols={} adopted=[{}]",
        init.name,
        init.circuit_yaml,
        init.symbols_kicad_sym,
        init.created_symbols,
        init.adopted_siblings.join(",")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use netloom_core::protocol::{
        ActiveBlockInfo, ExecutionMode, ExportArtifactKind, ExportedArtifact, OpenReviewPinInfo,
        ResolvedViewportTarget, ResponseMeta, SelectedComponentInfo, SelectedPinInfo,
        SelectedUnitInfo, ViewportCameraBounds, ViewportDrawer, ViewportTargetKind,
    };

    #[test]
    fn format_response_renders_export_across_human_agent_and_jsonl() {
        let resp = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::Export(ExportResult {
                out_dir: "/tmp/out".to_owned(),
                artifacts: vec![
                    ExportedArtifact {
                        kind: ExportArtifactKind::Netlist,
                        path: "/tmp/out/board.net".to_owned(),
                        bytes: 512,
                    },
                    ExportedArtifact {
                        kind: ExportArtifactKind::Schematic,
                        path: "/tmp/out/board.kicad_sch".to_owned(),
                        bytes: 2048,
                    },
                    ExportedArtifact {
                        kind: ExportArtifactKind::JlcpcbBom,
                        path: "/tmp/out/board_jlcpcb_bom.csv".to_owned(),
                        bytes: 128,
                    },
                ],
                netlist_components: Some(35),
                netlist_nets: Some(21),
                schematic_units: Some(39),
                schematic_pwr_flags: Some(3),
                schematic_no_connects: Some(1),
                bom_rows: Some(9),
                bom_placements: Some(23),
            }),
        );

        let human = format_response(&resp, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert!(human.contains("Exported 3 artifact(s) to /tmp/out:"));
        assert!(human.contains("[netlist] /tmp/out/board.net (512 bytes)"));
        assert!(human.contains("[schematic] /tmp/out/board.kicad_sch (2048 bytes)"));
        assert!(human.contains("[jlcpcb_bom] /tmp/out/board_jlcpcb_bom.csv (128 bytes)"));
        assert!(human.contains("Netlist: 35 components, 21 connected nets"));
        assert!(human.contains("Schematic: 39 units, 3 PWR_FLAG(s), 1 no-connect(s)"));
        assert!(human.contains("JLCPCB BOM: 9 unique lines, 23 SMD placements"));

        let agent = format_response(&resp, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert!(agent.contains("out_dir=/tmp/out"));
        assert!(agent.contains("netlist:/tmp/out/board.net"));
        assert!(agent.contains("schematic:/tmp/out/board.kicad_sch"));
        assert!(agent.contains("jlcpcb_bom:/tmp/out/board_jlcpcb_bom.csv"));
        assert!(agent.contains("netlist_components=35 netlist_nets=21"));
        assert!(agent.contains("schematic_units=39 schematic_pwr_flags=3 schematic_no_connects=1"));
        assert!(agent.contains("bom_rows=9 bom_placements=23"));

        let jsonl = format_response(&resp, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        let lines: Vec<serde_json::Value> = jsonl
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[1]["kind"], "export");
        assert_eq!(lines[1]["artifact_count"], 3);
        assert_eq!(lines[1]["schematic_units"], 39);
        assert_eq!(lines[1]["schematic_pwr_flags"], 3);
        assert_eq!(lines[1]["schematic_no_connects"], 1);
        assert_eq!(lines[2]["kind"], "artifact");
        assert_eq!(lines[3]["kind"], "artifact");
        assert_eq!(lines[4]["kind"], "artifact");
    }

    fn meta(mode: ExecutionMode) -> ResponseMeta {
        ResponseMeta {
            mode,
            revision: 3,
            dirty: false,
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn formats_viewport_responses_across_human_agent_and_jsonl() {
        let cam = ViewportCameraBounds {
            min_x: -10.0,
            min_y: -5.0,
            max_x: 110.0,
            max_y: 75.0,
            zoom: 12.0,
        };
        let target_u1 = ResolvedViewportTarget {
            kind: ViewportTargetKind::Component,
            id: "cmp_1".to_owned(),
            label: "U1".to_owned(),
        };
        let target_pre = ResolvedViewportTarget {
            kind: ViewportTargetKind::Net,
            id: "net_1".to_owned(),
            label: "PRE".to_owned(),
        };

        // Live ViewportState with every field populated
        let live_state = Response::success(
            meta(ExecutionMode::Ipc),
            ResponseData::ViewportState(Box::new(ViewportStateResult {
                status: ViewportStatus::Ok,
                selected_component: Some(SelectedComponentInfo {
                    id: "cmp_1".to_owned(),
                    refdes: "U1".to_owned(),
                    value: "TL074".to_owned(),
                }),
                selected_units: vec![SelectedUnitInfo {
                    id: "unt_1".to_owned(),
                    component_id: "cmp_1".to_owned(),
                    refdes: "U1".to_owned(),
                    unit_number: 1,
                    display_refdes: "U1A".to_owned(),
                    block: Some("input_preamp".to_owned()),
                }],
                selected_pin: Some(SelectedPinInfo {
                    unit_id: "unt_1".to_owned(),
                    component_id: "cmp_1".to_owned(),
                    refdes: "U1".to_owned(),
                    pin_number: "3".to_owned(),
                    pin_name: "+".to_owned(),
                    net: Some("PRE".to_owned()),
                }),
                illuminated_net: Some("PRE".to_owned()),
                highlighted_targets: vec![target_u1.clone(), target_pre.clone()],
                active_block: Some(ActiveBlockInfo {
                    id: "blk_1".to_owned(),
                    name: "input_preamp".to_owned(),
                }),
                active_drawer: Some(ViewportDrawer::ReviewPins),
                camera: Some(cam),
                open_review_pin: Some(OpenReviewPinInfo {
                    id: "rpn_1".to_owned(),
                    target: ReviewTarget::Component {
                        id: "cmp_1".to_owned(),
                    },
                    resolved: false,
                    orphaned: false,
                }),
            })),
        );

        let human =
            format_response(&live_state, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert!(human.contains("Viewport: live"));
        assert!(human.contains("U1 (TL074) [cmp_1]"));
        assert!(human.contains("U1A [unt_1]"));
        assert!(human.contains("U1.3 (+) -> PRE"));
        assert!(human.contains("Illuminated: Net PRE"));
        assert!(human.contains("component:U1, net:PRE"));
        assert!(human.contains("input_preamp [blk_1]"));
        assert!(human.contains("review_pins"));
        assert!(human.contains("rpn_1 (component:cmp_1)"));
        assert!(human.contains("zoom=12.00"));

        let agent =
            format_response(&live_state, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert!(agent.contains("status=ok"));
        assert!(agent.contains("component=U1:cmp_1"));
        assert!(agent.contains("units=[U1A:unt_1]"));
        assert!(agent.contains("pin=U1.3@PRE"));
        assert!(agent.contains("illuminated_net=PRE"));
        assert!(agent.contains("highlighted=[component:U1,net:PRE]"));
        assert!(agent.contains("block=input_preamp"));
        assert!(agent.contains("drawer=review_pins"));
        assert!(agent.contains("review_pin=rpn_1"));
        assert!(agent.contains("camera=-10.00,-5.00,110.00,75.00@12.00"));

        let jsonl =
            format_response(&live_state, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        assert!(jsonl.contains(r#""kind":"viewport_state""#));

        // Live ViewportFocus (with camera and without camera)
        let focus = Response::success(
            meta(ExecutionMode::Ipc),
            ResponseData::ViewportFocus(ViewportFocusResult {
                status: ViewportStatus::Ok,
                target: Some(target_u1.clone()),
                camera: Some(cam),
            }),
        );
        let focus_human =
            format_response(&focus, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert!(focus_human.contains("Focused component U1 [cmp_1]"));
        assert!(focus_human.contains("zoom=12.00"));
        let focus_agent =
            format_response(&focus, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert!(focus_agent.contains("target=component:U1 id=cmp_1"));
        let focus_jsonl =
            format_response(&focus, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        assert!(focus_jsonl.contains(r#""kind":"viewport_focus""#));

        let focus_no_cam = ViewportFocusResult {
            status: ViewportStatus::Ok,
            target: None,
            camera: None,
        };
        assert_eq!(
            format_viewport_focus_human(&focus_no_cam),
            "Focused target."
        );
        assert_eq!(format_viewport_focus_agent(&focus_no_cam), "status=ok");

        // Live ViewportHighlight (set + clear)
        let hl_set = Response::success(
            meta(ExecutionMode::Ipc),
            ResponseData::ViewportHighlight(ViewportHighlightResult {
                status: ViewportStatus::Ok,
                cleared: false,
                targets: vec![target_u1, target_pre],
            }),
        );
        assert_eq!(
            format_response(&hl_set, ResolvedPreset::Human, OutputFormat::Text).unwrap(),
            "Highlighted 2 target(s): component U1, net PRE."
        );
        assert_eq!(
            format_response(&hl_set, ResolvedPreset::Agent, OutputFormat::Text).unwrap(),
            "status=ok cleared=false targets=[component:U1,net:PRE]"
        );
        let hl_jsonl =
            format_response(&hl_set, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        assert!(hl_jsonl.contains(r#""kind":"viewport_highlight""#));

        let hl_clear = Response::success(
            meta(ExecutionMode::Ipc),
            ResponseData::ViewportHighlight(ViewportHighlightResult {
                status: ViewportStatus::Ok,
                cleared: true,
                targets: Vec::new(),
            }),
        );
        assert_eq!(
            format_response(&hl_clear, ResolvedPreset::Human, OutputFormat::Text).unwrap(),
            "Cleared viewport highlights."
        );
        assert_eq!(
            format_response(&hl_clear, ResolvedPreset::Agent, OutputFormat::Text).unwrap(),
            "status=ok cleared=true targets=[]"
        );

        // Headless gui_not_running across all three
        for resp in [
            Response::success(
                meta(ExecutionMode::Headless),
                ResponseData::ViewportState(Box::new(ViewportStateResult::gui_not_running())),
            ),
            Response::success(
                meta(ExecutionMode::Headless),
                ResponseData::ViewportFocus(ViewportFocusResult::gui_not_running()),
            ),
            Response::success(
                meta(ExecutionMode::Headless),
                ResponseData::ViewportHighlight(ViewportHighlightResult::gui_not_running()),
            ),
        ] {
            assert_eq!(
                format_response(&resp, ResolvedPreset::Human, OutputFormat::Text).unwrap(),
                "Viewport unavailable (gui_not_running)."
            );
            assert_eq!(
                format_response(&resp, ResolvedPreset::Agent, OutputFormat::Text).unwrap(),
                "status=gui_not_running"
            );
        }
    }

    #[test]
    fn format_describe_human_renders_blocks_power_rails_and_review_pins() {
        use netloom_core::model::PowerRail;
        use netloom_core::protocol::{BlockSummary, DescribeSummary, NetSummary};

        // Empty collections omit section headers
        let empty = DescribeResult {
            circuit_name: "empty".into(),
            revision: 1,
            search: None,
            summary: DescribeSummary {
                blocks: 0,
                components: 0,
                units: 0,
                pins: 0,
                nets: 0,
                power_rails: 0,
                erc_waivers: 0,
                review_pins: 0,
            },
            blocks: vec![],
            components: vec![],
            nets: vec![],
            review_pins: vec![],
        };
        let empty_out = format_describe_human(&empty);
        assert!(!empty_out.contains("Blocks ("));
        assert!(!empty_out.contains("Nets ("));
        assert!(!empty_out.contains("Review Pins ("));

        // Populated collections render blocks, internal vs externally-driven rails, and review pins
        let mut rp = ReviewPin::new(ReviewTarget::Circuit, "alice", "check decoupling", None);
        rp.id = "rp_1".into();
        let populated = DescribeResult {
            circuit_name: "amp".into(),
            revision: 3,
            search: None,
            summary: DescribeSummary {
                blocks: 1,
                components: 0,
                units: 0,
                pins: 0,
                nets: 3,
                power_rails: 2,
                erc_waivers: 0,
                review_pins: 1,
            },
            blocks: vec![BlockSummary {
                id: "blk_1".into(),
                name: "PWR".into(),
                parent_block: None,
                description: None,
                units: vec!["U1.1".into()],
            }],
            components: vec![],
            nets: vec![
                NetSummary {
                    id: "net_1".into(),
                    name: "VCC".into(),
                    net_class: None,
                    power_rail: Some(PowerRail {
                        drive: netloom_core::model::PowerRailDrive::External,
                    }),
                    pins: vec!["U1.1".into()],
                },
                NetSummary {
                    id: "net_2".into(),
                    name: "VREF".into(),
                    net_class: None,
                    power_rail: Some(PowerRail {
                        drive: netloom_core::model::PowerRailDrive::Internal,
                    }),
                    pins: vec![],
                },
                NetSummary {
                    id: "net_3".into(),
                    name: "SIG".into(),
                    net_class: None,
                    power_rail: None,
                    pins: vec!["U1.2".into()],
                },
            ],
            review_pins: vec![rp],
        };
        let out = format_describe_human(&populated);
        assert!(out.contains("Blocks (1):\n  - PWR [blk_1]: units=U1.1"));
        assert!(out.contains("  - VCC [power_rail:external] [net_1]: U1.1"));
        assert!(out.contains("  - VREF [power_rail] [net_2]: -"));
        assert!(out.contains("  - SIG [net_3]: U1.2"));
        assert!(out.contains("Review Pins (1):\n  - rp_1 [circuit] (open, 1 message(s))"));
    }

    #[test]
    fn format_query_human_and_agent_handle_three_column_tables() {
        let query = QueryResult {
            columns: vec!["a".into(), "bb".into(), "c".into()],
            rows: vec![vec![
                QueryValue::Integer(1),
                QueryValue::Text("x".into()),
                QueryValue::Integer(3),
            ]],
            row_count: 1,
        };
        assert_eq!(
            format_query_human(&query),
            "a | bb | c\n--+----+--\n1 | x  | 3\n(1 row)"
        );
        assert_eq!(
            format_query_agent(&query),
            "rows=1 columns=[a,bb,c]\n1\tx\t3"
        );
    }

    #[test]
    fn format_query_human_handles_unicode_cjk_control_chars_and_ragged_rows() {
        // Multi-byte SI units (Ω, µ), double-width CJK, combining mark (e + U+0301), and control chars.
        let query = QueryResult {
            columns: vec!["val".into(), "note".into()],
            rows: vec![
                vec![
                    QueryValue::Text("10kΩ".into()),
                    QueryValue::Text("抵抗".into()),
                ],
                vec![
                    QueryValue::Text("10µF".into()),
                    QueryValue::Text("e\u{0301}\ta\nb\rc\x1b[31m".into()),
                ],
            ],
            row_count: 2,
        };
        let rendered = format_query_human(&query);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(
            lines.len(),
            5,
            "multi-line cells must stay single-line:\n{rendered}"
        );
        // Header and separator display widths must match across all table lines.
        let header_w = UnicodeWidthStr::width(lines[0]);
        assert_eq!(UnicodeWidthStr::width(lines[1]), header_w);
        assert_eq!(UnicodeWidthStr::width(lines[2]), header_w);
        assert_eq!(UnicodeWidthStr::width(lines[3]), header_w);
        assert!(
            lines[2].contains("10kΩ") && lines[2].contains("抵抗"),
            "non-control Unicode must not be escaped:\n{rendered}"
        );
        assert!(lines[3].contains("\\u{1b}[31m"));
        assert!(lines[3].contains("a\\nb\\rc"));
        assert_eq!(sanitize_human_cell_text(r#"a'b"c\d"#), r#"a'b"c\d"#);

        // Ragged rows wider and shorter than query.columns never panic and align columns.
        let ragged = QueryResult {
            columns: vec!["c1".into()],
            rows: vec![
                vec![QueryValue::Integer(1), QueryValue::Text("extra".into())],
                vec![],
            ],
            row_count: 2,
        };
        assert_eq!(
            format_query_human(&ragged),
            "c1 |      \n---+------\n1  | extra\n   |      \n(2 rows)"
        );

        // Empty columns with non-empty row renders without short-circuiting.
        let no_headers = QueryResult {
            columns: vec![],
            rows: vec![vec![QueryValue::Text("x".into())]],
            row_count: 1,
        };
        assert_eq!(format_query_human(&no_headers), " \n-\nx\n(1 row)");

        // Truly empty result (no columns and no cells).
        let empty = QueryResult {
            columns: vec![],
            rows: vec![],
            row_count: 0,
        };
        assert_eq!(format_query_human(&empty), "(0 rows)");
    }

    #[test]
    fn format_parts_datasheet_human_renders_downloaded_and_cached_variants() {
        let downloaded = PartsDatasheetResult {
            lcsc: "C6972".into(),
            datasheet_path: "datasheets/C6972.pdf".into(),
            datasheet_url: Some("https://example.com/C6972.pdf".into()),
            cached: false,
        };
        assert_eq!(
            format_parts_datasheet_human(&downloaded),
            "Downloaded datasheet for C6972: datasheets/C6972.pdf\n  source: https://example.com/C6972.pdf"
        );

        let cached = PartsDatasheetResult {
            lcsc: "C6972".into(),
            datasheet_path: "datasheets/C6972.pdf".into(),
            datasheet_url: None,
            cached: true,
        };
        assert_eq!(
            format_parts_datasheet_human(&cached),
            "Reused cached datasheet for C6972: datasheets/C6972.pdf"
        );
    }

    #[test]
    fn format_response_renders_init_across_human_agent_json_and_jsonl() {
        let fresh = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::Init(InitResult {
                name: "vco".into(),
                circuit_yaml: "boards/vco.circuit.yaml".into(),
                symbols_kicad_sym: "boards/vco.symbols.kicad_sym".into(),
                created_symbols: true,
                adopted_siblings: Vec::new(),
            }),
        );

        let human = format_response(&fresh, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert_eq!(
            human,
            "Initialized boards/vco.circuit.yaml (name: vco).\n  created: boards/vco.symbols.kicad_sym"
        );

        let agent = format_response(&fresh, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert_eq!(
            agent,
            "ok name=vco circuit=boards/vco.circuit.yaml symbols=boards/vco.symbols.kicad_sym created_symbols=true adopted=[]"
        );

        let json_str = format_response(&fresh, ResolvedPreset::Agent, OutputFormat::Json).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["data"]["kind"], "init");
        assert_eq!(parsed["data"]["name"], "vco");

        let jsonl = format_response(&fresh, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        let lines: Vec<&str> = jsonl.lines().collect();
        assert_eq!(lines.len(), 2);
        let init_rec: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(init_rec["kind"], "init");
        assert_eq!(init_rec["data"]["circuit_yaml"], "boards/vco.circuit.yaml");

        let adopted = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::Init(InitResult {
                name: "main".into(),
                circuit_yaml: "main.circuit.yaml".into(),
                symbols_kicad_sym: "main.symbols.kicad_sym".into(),
                created_symbols: false,
                adopted_siblings: vec!["main.symbols.kicad_sym".into()],
            }),
        );
        let adopted_human =
            format_response(&adopted, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert_eq!(
            adopted_human,
            "Initialized main.circuit.yaml (name: main).\n  adopted: main.symbols.kicad_sym"
        );
    }

    #[test]
    fn symbol_refresh_formatting_handles_empty_non_empty_escaping_and_truncation() {
        use netloom_core::symbol::{
            SymbolDiagnosticKind, SymbolRefreshDiagnostic, SymbolRefreshReport,
        };

        let empty_resp = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::SymbolRefresh(SymbolRefreshReport {
                refreshed: vec!["Device:R".into()],
                materialized_custom: Vec::new(),
                preserved: Vec::new(),
                total_locked: 1,
                diagnostics: Vec::new(),
            }),
        );
        assert_eq!(
            format_response(&empty_resp, ResolvedPreset::Human, OutputFormat::Text).unwrap(),
            "Refreshed symbol lockfile: 1 total locked (1 refreshed, 0 custom materialized, 0 preserved)."
        );
        assert_eq!(
            format_response(&empty_resp, ResolvedPreset::Agent, OutputFormat::Text).unwrap(),
            "ok total_locked=1 refreshed=1 custom=0 preserved=0"
        );
        let empty_jsonl =
            format_response(&empty_resp, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        assert!(!empty_jsonl.contains("diagnostics"));

        // Non-empty with spaces and newlines
        let diag_resp = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::SymbolRefresh(SymbolRefreshReport {
                refreshed: vec!["Vendor:Good".into()],
                materialized_custom: Vec::new(),
                preserved: Vec::new(),
                total_locked: 1,
                diagnostics: vec![SymbolRefreshDiagnostic {
                    source_file: "/tmp/my libs/Vendor.kicad_sym".into(),
                    symbol_id: "Vendor:Bad Part".into(),
                    kind: SymbolDiagnosticKind::SkippedMalformed,
                    message: "line1\nline2".into(),
                }],
            }),
        );
        let human = format_response(&diag_resp, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert!(human.contains("Diagnostics (1):"));
        assert!(human.contains(
            "- [skipped_malformed] Vendor:Bad Part (/tmp/my libs/Vendor.kicad_sym): line1\\nline2"
        ));

        let agent = format_response(&diag_resp, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert!(
            agent.starts_with("ok total_locked=1 refreshed=1 custom=0 preserved=0 diagnostics=1\n")
        );
        assert!(agent.contains(
            "diagnostic kind=skipped_malformed symbol=\"Vendor:Bad Part\" source=\"/tmp/my libs/Vendor.kicad_sym\" message=line1\\nline2"
        ));

        // >20 diagnostics truncate Human and Agent text, while JSONL stays lossless.
        let many_diags: Vec<SymbolRefreshDiagnostic> = (0..25)
            .map(|i| SymbolRefreshDiagnostic {
                source_file: "Vendor.kicad_sym".into(),
                symbol_id: format!("Vendor:Bad{i:02}"),
                kind: SymbolDiagnosticKind::SkippedMalformed,
                message: "truncated property".into(),
            })
            .collect();
        let many_resp = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::SymbolRefresh(SymbolRefreshReport {
                refreshed: vec!["Vendor:Good".into()],
                materialized_custom: Vec::new(),
                preserved: Vec::new(),
                total_locked: 1,
                diagnostics: many_diags,
            }),
        );
        let many_human =
            format_response(&many_resp, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert!(
            many_human.contains("... and 5 more diagnostics (use --format jsonl for full list)")
        );
        let many_agent =
            format_response(&many_resp, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert!(
            many_agent.contains("... and 5 more diagnostics (use --format jsonl for full list)")
        );
        let many_jsonl =
            format_response(&many_resp, ResolvedPreset::Agent, OutputFormat::Jsonl).unwrap();
        let data_line: serde_json::Value =
            serde_json::from_str(many_jsonl.lines().nth(1).unwrap()).unwrap();
        assert_eq!(
            data_line["data"]["diagnostics"].as_array().unwrap().len(),
            25
        );
    }

    #[test]
    fn symbol_refresh_formatting_does_not_truncate_at_exact_limit() {
        use netloom_core::symbol::{
            SymbolDiagnosticKind, SymbolRefreshDiagnostic, SymbolRefreshReport,
        };

        let exact_diags: Vec<SymbolRefreshDiagnostic> = (0..MAX_TEXT_SYMBOL_DIAGNOSTICS)
            .map(|i| SymbolRefreshDiagnostic {
                source_file: "Vendor.kicad_sym".into(),
                symbol_id: format!("Vendor:Exact{i:02}"),
                kind: SymbolDiagnosticKind::SkippedMalformed,
                message: "truncated property".into(),
            })
            .collect();
        let exact_resp = Response::success(
            meta(ExecutionMode::Headless),
            ResponseData::SymbolRefresh(SymbolRefreshReport {
                refreshed: vec!["Vendor:Good".into()],
                materialized_custom: Vec::new(),
                preserved: Vec::new(),
                total_locked: 1,
                diagnostics: exact_diags,
            }),
        );
        let last_id = format!("Vendor:Exact{:02}", MAX_TEXT_SYMBOL_DIAGNOSTICS - 1);

        let exact_human =
            format_response(&exact_resp, ResolvedPreset::Human, OutputFormat::Text).unwrap();
        assert!(exact_human.contains(&last_id));
        assert!(!exact_human.contains("more diagnostics"));

        let exact_agent =
            format_response(&exact_resp, ResolvedPreset::Agent, OutputFormat::Text).unwrap();
        assert!(exact_agent.contains(&last_id));
        assert!(!exact_agent.contains("more diagnostics"));
    }
}
