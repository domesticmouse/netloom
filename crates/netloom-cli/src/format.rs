//! BAML-style output formatting for `human` / `agent` presets and `text` / `json` / `jsonl` formats.

use std::fmt::Write as _;

use anyhow::Result;
use netloom_core::protocol::{DescribeResult, Response, ResponseData};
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
        match data {
            ResponseData::Batch(batch) => {
                lines.push(serde_json::to_string(&json!({
                    "kind": "batch",
                    "data": batch,
                }))?);
            }
            ResponseData::Describe(desc) => {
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
            }
            ResponseData::SymbolRefresh(report) => {
                lines.push(serde_json::to_string(&json!({
                    "kind": "symbol_refresh",
                    "data": report,
                }))?);
            }
        }
    }

    Ok(lines.join("\n"))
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

    out.trim_end().to_owned()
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

    out.trim_end().to_owned()
}
