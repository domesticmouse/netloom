//! Native macOS desktop GUI (`netloom-gui`) for Netloom Phase 2 RTS interactive schematic.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use netloom_gui::app::{LoadedBoard, run_app_with_socket};

/// Default benchmark fixture opened when no board path is supplied on the command line.
const DEFAULT_FIXTURE_BOARD: &str =
    "fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml";

#[derive(Debug, Parser)]
#[command(
    name = "netloom-gui",
    about = "Native macOS RTS interactive schematic viewer and Sheet Layout editor for Netloom"
)]
struct Cli {
    /// Path to a board stem or any sibling file (`<board>.circuit.yaml`, `.layout.yaml`, `.symbols.kicad_sym`).
    #[arg(value_name = "BOARD")]
    board: Option<PathBuf>,

    /// Optional explicit `AF_UNIX` IPC socket path (overrides `NETLOOM_IPC_SOCKET`).
    #[arg(long = "ipc-socket", value_name = "PATH")]
    ipc_socket: Option<PathBuf>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let board_path = cli
        .board
        .unwrap_or_else(|| PathBuf::from(DEFAULT_FIXTURE_BOARD));
    let loaded = LoadedBoard::open(board_path)?;
    run_app_with_socket(loaded, cli.ipc_socket);
    Ok(())
}
