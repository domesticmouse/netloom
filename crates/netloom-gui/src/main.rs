//! Native macOS desktop GUI (`netloom-gui`) for Netloom Phase 2 RTS interactive schematic.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use netloom_core::error::CoreError;
use netloom_core::persistence::{CircuitStore, DEFAULT_CIRCUIT_FILE};
use netloom_gui::app::{LoadedCircuit, run_app_with_socket};

#[derive(Debug, Parser)]
#[command(
    name = "netloom-gui",
    version,
    about = "Native macOS RTS interactive schematic viewer and Sheet Layout editor for Netloom"
)]
struct Cli {
    /// Path to a Circuit stem or any sibling file (`<circuit>.circuit.yaml`, `.layout.yaml`, `.symbols.kicad_sym`).
    /// Defaults to `main.circuit.yaml` in the current directory.
    #[arg(value_name = "CIRCUIT")]
    circuit: Option<PathBuf>,

    /// Optional explicit `AF_UNIX` IPC socket path (overrides `NETLOOM_IPC_SOCKET`).
    #[arg(long = "ipc-socket", value_name = "PATH")]
    ipc_socket: Option<PathBuf>,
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

fn load_circuit_for_cli(cli_circuit: Option<&Path>) -> Result<LoadedCircuit, String> {
    let target = cli_circuit.unwrap_or_else(|| Path::new(DEFAULT_CIRCUIT_FILE));
    let store = CircuitStore::try_new(target).map_err(|err| err.to_string())?;
    let resolved_yaml = store.paths().circuit_yaml.clone();

    LoadedCircuit::open(target).map_err(|err| {
        let is_circuit_not_found = err.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<CoreError>(),
                Some(CoreError::Io(io_err)) if io_err.kind() == ErrorKind::NotFound
            )
        });
        if is_circuit_not_found {
            let init_cmd = match cli_circuit {
                None => "netloom init".to_owned(),
                Some(arg) => format!(
                    "netloom --circuit {} init",
                    shell_quote_arg(&arg.to_string_lossy())
                ),
            };
            format!(
                "circuit file not found: {}\nhint: run '{init_cmd}' to create it",
                resolved_yaml.display()
            )
        } else {
            format!("{err:#}")
        }
    })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match load_circuit_for_cli(cli.circuit.as_deref()) {
        Ok(loaded) => {
            run_app_with_socket(loaded, cli.ipc_socket);
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("netloom-gui: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn load_circuit_for_cli_formats_default_and_quoted_custom_not_found_hints() {
        let dir = tempfile::tempdir().unwrap();
        let missing_default = dir.path().join("main.circuit.yaml");
        let err_custom = load_circuit_for_cli(Some(&missing_default)).unwrap_err();
        assert!(err_custom.contains("circuit file not found:"));
        assert!(err_custom.contains("hint: run 'netloom --circuit "));
        assert!(err_custom.contains(" init' to create it"));

        let spaced = dir.path().join("My Board.circuit.yaml");
        let err_spaced = load_circuit_for_cli(Some(&spaced)).unwrap_err();
        assert!(
            err_spaced.contains(&format!("'{}'", spaced.display())),
            "expected shell-quoted path in hint, got: {err_spaced}"
        );
    }

    #[test]
    fn load_circuit_for_cli_omits_init_hint_for_parse_errors() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("broken.circuit.yaml");
        fs::write(&bad, ":::not valid yaml[[[").unwrap();

        let err = load_circuit_for_cli(Some(&bad)).unwrap_err();
        assert!(
            !err.contains("netloom init"),
            "parse error must not emit netloom init hint: {err}"
        );
    }

    #[test]
    fn shell_quote_arg_leaves_simple_paths_unquoted_and_quotes_spaces() {
        assert_eq!(
            shell_quote_arg("boards/vco.circuit.yaml"),
            "boards/vco.circuit.yaml"
        );
        assert_eq!(
            shell_quote_arg("My Board.circuit.yaml"),
            "'My Board.circuit.yaml'"
        );
        assert_eq!(
            shell_quote_arg("bob's.circuit.yaml"),
            "'bob'\\''s.circuit.yaml'"
        );
    }
}
