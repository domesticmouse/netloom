#!/usr/bin/env bash
set -euo pipefail

# Phase 3 Verification Gate:
# 1. Validates the local Antigravity plugin bundle (`plugins/netloom/`).
# 2. Runs the plugin structure + `.mcp.json` security audit + MCP stdio 4-step gate (`netloom-cli`).
# 3. Runs the live `netloom-gui` 4-step collaborative loop gate (`netloom-gui`, macOS).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if command -v agy >/dev/null 2>&1; then
  echo "==> Validating plugins/netloom with agy CLI"
  agy plugin validate plugins/netloom
else
  echo "==> agy CLI not found on PATH; skipping agy plugin validate (Rust tests still validate manifest & security)"
fi

echo "==> Running plugin bundle & MCP stdio Phase 3 verification gate (netloom-cli)"
cargo test -p netloom-cli --test plugin_bundle --locked

if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "==> Running live netloom-gui Phase 3 verification gate (netloom-gui)"
  cargo test -p netloom-gui --test phase3_agy_gate --locked
fi

echo "==> Phase 3 verification gate passed!"
