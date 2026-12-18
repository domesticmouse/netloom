//! Companion CLI binary (`netloom`) for headless and live-GUI circuit capture.

mod cli;
mod dispatch;
mod format;

use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use netloom_core::protocol::{BatchOp, Request};
use netloom_core::symbol::CustomSymbolSpec;

use crate::cli::{BatchArgs, Cli, Command, SymbolRefreshArgs, SymbolSubcommand};
use crate::dispatch::dispatch_headless;
use crate::format::format_response;

fn main() -> ExitCode {
    match run() {
        Ok(ok) if ok => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("netloom: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<bool> {
    let args = Cli::parse();
    let preset = args.output_preset.resolve();

    let request = match args.command {
        Command::Batch(batch_args) => parse_batch_request(&batch_args)?,
        Command::Describe(describe_args) => Request::Describe {
            search: describe_args.search,
        },
        Command::Query(query_args) => Request::Query {
            sql: query_args.sql,
        },
        Command::Symbol(symbol_args) => match symbol_args.command {
            SymbolSubcommand::Refresh(refresh_args) => parse_symbol_refresh_request(&refresh_args)?,
        },
    };

    let response = dispatch_headless(&args.board, request);
    let rendered = format_response(&response, preset, args.output_format)?;
    println!("{rendered}");
    Ok(response.ok)
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum BatchInput {
    Envelope {
        #[serde(default)]
        expected_revision: Option<u64>,
        ops: Vec<BatchOp>,
    },
    Ops(Vec<BatchOp>),
}

fn parse_batch_request(args: &BatchArgs) -> Result<Request> {
    let raw = if let Some(path) = &args.file {
        fs::read_to_string(path)
            .with_context(|| format!("failed to read batch file '{}'", path.display()))?
    } else if args.stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .context("failed to read batch JSON from stdin")?;
        buf
    } else {
        bail!("must specify either --file <PATH> or --stdin for `netloom batch`");
    };

    let input: BatchInput =
        serde_json::from_str(&raw).context("failed to parse batch JSON payload")?;
    let (payload_rev, ops) = match input {
        BatchInput::Envelope {
            expected_revision,
            ops,
        } => (expected_revision, ops),
        BatchInput::Ops(ops) => (None, ops),
    };

    Ok(Request::Batch {
        expected_revision: args.expected_revision.or(payload_rev),
        ops,
    })
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum CustomSymbolInput {
    Many(Vec<CustomSymbolSpec>),
    One(CustomSymbolSpec),
}

fn parse_symbol_refresh_request(args: &SymbolRefreshArgs) -> Result<Request> {
    let custom_symbols = match &args.custom_symbol_file {
        Some(path) => {
            let raw = fs::read_to_string(path).with_context(|| {
                format!("failed to read custom symbol file '{}'", path.display())
            })?;
            match serde_json::from_str::<CustomSymbolInput>(&raw)
                .context("failed to parse custom symbol JSON")?
            {
                CustomSymbolInput::Many(list) => list,
                CustomSymbolInput::One(single) => vec![single],
            }
        }
        None => Vec::new(),
    };

    Ok(Request::SymbolRefresh {
        kicad_lib_dirs: args
            .kicad_lib_dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        local_sym_files: args
            .local_sym_files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        custom_symbols,
        requested_symbols: args.symbols.clone(),
    })
}
