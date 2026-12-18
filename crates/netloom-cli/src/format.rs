//! BAML-style output formatting for `human` / `agent` presets and `text` / `json` / `jsonl` formats.

use std::fmt::Write as _;

use anyhow::Result;
use netloom_core::erc::{ErcReport, ErcSeverity};
use netloom_core::model::{ReviewPin, ReviewTarget};
use netloom_core::protocol::{
    DescribeResult, PartsDatasheetResult, PartsSearchResult, QueryResult, QueryValue, Response,
    ResponseData,
};
use serde_json::json;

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

fn append_jsonl_data(lines: &mut Vec<String>, data: &ResponseData) -> Result<()> {
    match data {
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
            ResolvedPreset::Human => format!(
                "Refreshed symbol lockfile: {} total locked ({} refreshed, {} custom materialized, {} preserved).",
                report.total_locked,
                report.refreshed.len(),
                report.materialized_custom.len(),
                report.preserved.len()
            ),
            ResolvedPreset::Agent => format!(
                "ok total_locked={} refreshed={} custom={} preserved={}",
                report.total_locked,
                report.refreshed.len(),
                report.materialized_custom.len(),
                report.preserved.len()
            ),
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
                Some(pr) if pr.externally_driven => " [power_rail:externally_driven]",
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
            let mode = if pr.externally_driven { "ext" } else { "int" };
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

fn format_query_human(query: &QueryResult) -> String {
    if query.columns.is_empty() {
        return "(0 rows)".to_owned();
    }

    let formatted_rows: Vec<Vec<String>> = query
        .rows
        .iter()
        .map(|row| row.iter().map(format_cell_human).collect())
        .collect();

    let mut widths: Vec<usize> = query.columns.iter().map(String::len).collect();
    for row in &formatted_rows {
        for (idx, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(idx) {
                *w = (*w).max(cell.len());
            }
        }
    }

    let mut out = String::new();
    for (idx, col) in query.columns.iter().enumerate() {
        if idx > 0 {
            out.push_str(" | ");
        }
        let _ = write!(out, "{col:<width$}", width = widths[idx]);
    }
    out.push('\n');

    for (idx, width) in widths.iter().enumerate() {
        if idx > 0 {
            out.push_str("-+-");
        }
        for _ in 0..*width {
            out.push('-');
        }
    }
    out.push('\n');

    for row in &formatted_rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx > 0 {
                out.push_str(" | ");
            }
            let _ = write!(out, "{cell:<width$}", width = widths[idx]);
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

fn format_cell_human(val: &QueryValue) -> String {
    match val {
        QueryValue::Null => "NULL".to_owned(),
        QueryValue::Integer(i) => i.to_string(),
        QueryValue::Real(f) => f.to_string(),
        QueryValue::Text(s) => s.clone(),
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
