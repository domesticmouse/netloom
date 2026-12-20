//! Native macOS desktop GUI (`netloom-gui`) for Netloom Phase 2 RTS interactive schematic.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use netloom_core::error::CoreError;
use netloom_core::persistence::{CircuitPaths, DEFAULT_CIRCUIT_FILE};
use netloom_gui::app::run_app_with_socket;
use netloom_gui::session::DocumentSession;

#[derive(Debug, Parser)]
#[command(
    name = "netloom-gui",
    version = netloom_build_info::DISPLAY_VERSION,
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

fn load_circuit_for_cli(cli_circuit: Option<&Path>) -> Result<DocumentSession, String> {
    let target = cli_circuit.unwrap_or_else(|| Path::new(DEFAULT_CIRCUIT_FILE));
    let resolved_yaml = CircuitPaths::from_path(target).circuit_yaml;

    DocumentSession::open(target).map_err(|err| {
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
        Ok(session) => {
            run_app_with_socket(session, cli.ipc_socket);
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
        let err_custom = load_circuit_for_cli(Some(&missing_default))
            .err()
            .expect("expected error");
        assert!(err_custom.contains("circuit file not found:"));
        assert!(err_custom.contains("hint: run 'netloom --circuit "));
        assert!(err_custom.contains(" init' to create it"));

        let spaced = dir.path().join("My Board.circuit.yaml");
        let err_spaced = load_circuit_for_cli(Some(&spaced))
            .err()
            .expect("expected error");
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

        let err = load_circuit_for_cli(Some(&bad))
            .err()
            .expect("expected error");
        assert!(
            !err.contains("netloom init"),
            "parse error must not emit netloom init hint: {err}"
        );
    }

    #[test]
    fn load_circuit_for_cli_fails_on_duplicate_refdes_without_panic_or_init_hint() {
        use netloom_core::model::{AssemblyBucket, Circuit, Component, Sourcing, Unit};
        use netloom_core::persistence::CircuitStore;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dup.circuit.yaml");
        let store = CircuitStore::try_new(&path).unwrap();
        let mut circuit = Circuit::new("dup_test");
        for id in ["cmp_1", "cmp_2"] {
            circuit.components.push(Component {
                id: id.into(),
                refdes: "R1".into(),
                symbol_id: "Lib:R".into(),
                value: "10k".into(),
                footprint: None,
                sourcing: Sourcing::default(),
                assembly_bucket: AssemblyBucket::BasicSmd,
                units: vec![Unit::new(1, None, None, vec![])],
            });
        }
        store.save_circuit(&circuit).unwrap();

        let err = load_circuit_for_cli(Some(&path))
            .err()
            .expect("duplicate refdes must fail SQLite projection init at startup");
        assert!(
            !err.contains("netloom init"),
            "SQLite projection error must not emit netloom init hint: {err}"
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
