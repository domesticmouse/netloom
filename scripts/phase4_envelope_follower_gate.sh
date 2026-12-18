#!/usr/bin/env bash
set -euo pipefail

# Phase 4 Verification Gate (Issue #17):
# 1. Runs the full 80-part EnvelopeFollower CLI + MCP + KiCad 10 ERC/netlist/BOM parity gate (`netloom-cli`).
# 2. Runs the live `netloom-gui` 80-part scene/IPC/export parity gate (`netloom-gui`, macOS).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if [[ -x "/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli" ]] || command -v kicad-cli >/dev/null 2>&1; then
  echo "==> kicad-cli detected: full KiCad 10 ERC + netlist/DNP parity checks enabled"
else
  echo "==> kicad-cli not found on PATH: running offline golden & reference parity checks"
fi

echo "==> Running Phase 4 full EnvelopeFollower CLI/MCP/KiCad parity gate (netloom-cli)"
cargo test -p netloom-cli --test phase4_envelope_follower_gate --locked

if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "==> Running Phase 4 full EnvelopeFollower live GUI IPC gate (netloom-gui)"
  cargo test -p netloom-gui --test phase4_envelope_follower_gui_gate --locked
fi

echo "==> Phase 4 verification gate passed!"
