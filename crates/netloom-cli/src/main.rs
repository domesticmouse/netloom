//! Companion CLI binary (`netloom`) for headless and live-GUI circuit capture.

mod agents;
mod cli;
mod dispatch;
mod format;
mod mcp;
mod parts;

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use netloom_core::error::ErrorCode;
use netloom_core::persistence::{CircuitStore, CreateCircuitError, DEFAULT_CIRCUIT_FILE};
use netloom_core::protocol::{
    BatchOp, ErrorPayload, ExecutionMode, InitResult, Request, Response, ResponseData,
    ResponseMeta, ReviewPinAction, ReviewTargetSpec,
};
use netloom_core::symbol::CustomSymbolSpec;

use crate::cli::{
    AgentsSubcommand, BatchArgs, Cli, Command, DiagnosticFormat, OutputFormat, PartsSubcommand,
    ReviewPinAddArgs, ReviewPinSubcommand, ReviewTargetKindArg, SymbolRefreshArgs,
    SymbolSubcommand, ViewportSubcommand,
};
use crate::dispatch::{DispatchOptions, dispatch_dual_mode};
use crate::format::format_response;
use crate::parts::{PartsClient, PartsConfig, into_response};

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

    if matches!(args.command, Command::Mcp) {
        let dispatch_opts = DispatchOptions {
            force_headless: args.headless,
            ipc_socket: args.ipc_socket,
        };
        mcp::run_mcp_server(args.circuit, dispatch_opts)?;
        return Ok(true);
    }

    let preset = args.output_preset.resolve();

    let mut output_format = args.output_format;

    let response = match args.command {
        Command::Agents(agents_args) => {
            execute_agents_command(&agents_args.command, preset, output_format)?;
            return Ok(true);
        }
        Command::Init(init_args) => execute_init(&args.circuit, init_args.adopt),
        Command::Parts(parts_args) => {
            let client = PartsClient::new(PartsConfig::from_env());
            match parts_args.command {
                PartsSubcommand::Search(search_args) => into_response(
                    client.search(
                        &search_args.query,
                        search_args.basic_only,
                        search_args.limit,
                    ),
                    ResponseData::PartsSearch,
                ),
                PartsSubcommand::Datasheet(ds_args) => into_response(
                    client.fetch_datasheet(&ds_args.lcsc_id, &ds_args.out_dir),
                    ResponseData::PartsDatasheet,
                ),
            }
        }
        other => {
            let dispatch_opts = DispatchOptions {
                force_headless: args.headless,
                ipc_socket: args.ipc_socket.clone(),
            };
            let request = match other {
                Command::Batch(batch_args) => parse_batch_request(&batch_args)?,
                Command::Check(check_args) => {
                    if check_args.diagnostic_format == DiagnosticFormat::Json
                        && output_format == OutputFormat::Text
                    {
                        output_format = OutputFormat::Json;
                    }
                    Request::Check
                }
                Command::Describe(describe_args) => Request::Describe {
                    search: describe_args.search,
                },
                Command::Export(export_args) => Request::Export {
                    net: export_args.net,
                    sch: export_args.sch,
                    bom: export_args.bom,
                    out_dir: export_args
                        .out_dir
                        .map(|p| p.to_string_lossy().into_owned()),
                },
                Command::Query(query_args) => Request::Query {
                    sql: query_args.sql,
                },
                Command::ReviewPin(rp_args) => parse_review_pin_request(rp_args.command)?,
                Command::Save => Request::Save,
                Command::Symbol(symbol_args) => match symbol_args.command {
                    SymbolSubcommand::Refresh(refresh_args) => {
                        parse_symbol_refresh_request(&refresh_args)?
                    }
                },
                Command::Viewport(viewport_args) => match viewport_args.command {
                    ViewportSubcommand::State => Request::ViewportState,
                    ViewportSubcommand::Focus(focus_args) => Request::ViewportFocus {
                        target: focus_args.target,
                    },
                    ViewportSubcommand::Highlight(hl_args) => Request::ViewportHighlight {
                        targets: hl_args.targets,
                        clear: false,
                    },
                    ViewportSubcommand::Clear => Request::ViewportHighlight {
                        targets: Vec::new(),
                        clear: true,
                    },
                },
                Command::Agents(_) | Command::Init(_) | Command::Mcp | Command::Parts(_) => {
                    unreachable!()
                }
            };
            dispatch_dual_mode(&args.circuit, request, &dispatch_opts)
        }
    };

    let rendered = format_response(&response, preset, output_format)?;
    write_stdout_line(&mut io::stdout().lock(), &rendered)?;

    let exit_ok = match &response.data {
        Some(ResponseData::Check(report)) => response.ok && report.passed,
        _ => response.ok,
    };
    Ok(exit_ok)
}

fn execute_agents_command(
    command: &AgentsSubcommand,
    preset: crate::cli::ResolvedPreset,
    output_format: OutputFormat,
) -> Result<()> {
    let result = match command {
        AgentsSubcommand::Install(install_args) => agents::install_agy_plugin(&install_args.dir)?,
    };
    let rendered = agents::format_install_result(&result, preset, output_format)?;
    write_stdout_line(&mut io::stdout().lock(), &rendered)?;
    Ok(())
}

fn shell_quote_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'-'))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn execute_init(circuit_arg: &Path, adopt: bool) -> Response {
    let headless_meta = ResponseMeta {
        revision: 0,
        dirty: false,
        mode: ExecutionMode::Headless,
    };
    let store = match CircuitStore::try_new(circuit_arg) {
        Ok(store) => store,
        Err(err) => return Response::failure(headless_meta, &err),
    };

    match store.create_circuit(adopt) {
        Ok(created) => {
            let paths = store.paths();
            Response::success(
                ResponseMeta {
                    revision: created.circuit.revision,
                    dirty: false,
                    mode: ExecutionMode::Headless,
                },
                ResponseData::Init(InitResult {
                    name: created.circuit.name,
                    circuit_yaml: paths.circuit_yaml.display().to_string(),
                    symbols_kicad_sym: paths.symbols_kicad_sym.display().to_string(),
                    created_symbols: created.created_symbols,
                    adopted_siblings: created
                        .adopted_siblings
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect(),
                }),
            )
        }
        Err(CreateCircuitError::CircuitAlreadyExists { path }) => Response::failure_payload(
            headless_meta,
            ErrorPayload {
                code: ErrorCode::Conflict,
                message: format!("circuit already exists: {}", path.display()),
                expected_revision: None,
                actual_revision: None,
            },
        ),
        Err(CreateCircuitError::ExistingSiblings {
            circuit_yaml,
            siblings,
        }) => {
            let sibling_list: Vec<String> =
                siblings.iter().map(|p| p.display().to_string()).collect();
            let adopt_cmd = if circuit_arg == Path::new(DEFAULT_CIRCUIT_FILE) {
                "netloom init --adopt".to_owned()
            } else {
                format!(
                    "netloom --circuit {} init --adopt",
                    shell_quote_arg(&circuit_arg.to_string_lossy())
                )
            };
            Response::failure_payload(
                headless_meta,
                ErrorPayload {
                    code: ErrorCode::Conflict,
                    message: format!(
                        "sibling file(s) already exist for {}: {}; run '{}' to adopt them",
                        circuit_yaml.display(),
                        sibling_list.join(", "),
                        adopt_cmd
                    ),
                    expected_revision: None,
                    actual_revision: None,
                },
            )
        }
        Err(CreateCircuitError::Core(err)) => Response::failure(headless_meta, &err),
    }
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
        save: args.save,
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
        skip_malformed: args.skip_malformed,
    })
}

fn parse_review_pin_request(subcommand: ReviewPinSubcommand) -> Result<Request> {
    let action = match subcommand {
        ReviewPinSubcommand::Add(add_args) => {
            let target = build_review_target_spec(&add_args)?;
            ReviewPinAction::Add {
                target,
                author: add_args.author,
                body: add_args.body,
                owner: add_args.owner,
            }
        }
        ReviewPinSubcommand::Reply(reply_args) => ReviewPinAction::Reply {
            id: reply_args.id,
            author: reply_args.author,
            body: reply_args.body,
        },
        ReviewPinSubcommand::Resolve(resolve_args) => ReviewPinAction::Resolve {
            id: resolve_args.id,
            resolved: !resolve_args.reopen,
            author: resolve_args.author,
            note: resolve_args.note,
        },
    };
    Ok(Request::ReviewPin { action })
}

fn build_review_target_spec(args: &ReviewPinAddArgs) -> Result<ReviewTargetSpec> {
    let require_target = |kind_label: &str| -> Result<String> {
        args.target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("--target is required when --target-kind is '{kind_label}'")
            })
    };

    Ok(match args.target_kind {
        ReviewTargetKindArg::Circuit => ReviewTargetSpec::Circuit,
        ReviewTargetKindArg::Block => ReviewTargetSpec::Block {
            target: require_target("block")?,
        },
        ReviewTargetKindArg::Component => ReviewTargetSpec::Component {
            target: require_target("component")?,
        },
        ReviewTargetKindArg::Unit => ReviewTargetSpec::Unit {
            target: require_target("unit")?,
        },
        ReviewTargetKindArg::Pin => ReviewTargetSpec::Pin {
            target: require_target("pin")?,
        },
        ReviewTargetKindArg::Net => ReviewTargetSpec::Net {
            target: require_target("net")?,
        },
    })
}

fn write_stdout_line(writer: &mut impl Write, line: &str) -> io::Result<()> {
    match writeln!(writer, "{line}") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter(io::ErrorKind);

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(self.0, "simulated write error"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_stdout_line_swallows_broken_pipe_and_propagates_other_errors() {
        let mut buf = Vec::new();
        write_stdout_line(&mut buf, "hello").unwrap();
        assert_eq!(buf, b"hello\n");

        let mut broken = FailingWriter(io::ErrorKind::BrokenPipe);
        assert!(write_stdout_line(&mut broken, "ignored").is_ok());

        let mut denied = FailingWriter(io::ErrorKind::PermissionDenied);
        let err = write_stdout_line(&mut denied, "fails").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
