# Scripts

## Overview

Shell gate scripts that execute end-to-end verification checks for the Netloom workspace from the repository root, combining optional plugin manifest validation and environment probing with locked Rust integration test suites in `netloom-cli` and (on macOS) `netloom-gui`.

## Interface

- `[scripts/phase3_agy_gate.sh:#!/usr/bin/env bash]` — Bash gate entrypoint taking no CLI arguments or positional parameters; resolves `ROOT_DIR` from `BASH_SOURCE[0]` and exits `0` on success or non-zero on command failure.
  - `[scripts/phase3_agy_gate.sh:agy plugin validate plugins/netloom]` — Conditionally invoked when `command -v agy` succeeds.
  - `[scripts/phase3_agy_gate.sh:cargo test -p netloom-cli --test plugin_bundle --locked]` — Unconditionally invoked Rust integration test target.
  - `[scripts/phase3_agy_gate.sh:cargo test -p netloom-gui --test phase3_agy_gate --locked]` — Conditionally invoked Rust integration test target when `uname -s` equals `Darwin`.
- `[scripts/phase4_envelope_follower_gate.sh:#!/usr/bin/env bash]` — Bash gate entrypoint taking no CLI arguments or positional parameters; resolves `ROOT_DIR` from `BASH_SOURCE[0]` and exits `0` on success or non-zero on command failure.
  - `[scripts/phase4_envelope_follower_gate.sh:kicad-cli]` — Probes `/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli` (`-x`) or `command -v kicad-cli` for status logging only (not directly invoked by the script).
  - `[scripts/phase4_envelope_follower_gate.sh:cargo test -p netloom-cli --test phase4_envelope_follower_gate --locked]` — Unconditionally invoked Rust integration test target.
  - `[scripts/phase4_envelope_follower_gate.sh:cargo test -p netloom-gui --test phase4_envelope_follower_gui_gate --locked]` — Conditionally invoked Rust integration test target when `uname -s` equals `Darwin`.

## Invariants

- `[scripts/phase3_agy_gate.sh:set -euo pipefail]` and `[scripts/phase4_envelope_follower_gate.sh:set -euo pipefail]` — Both scripts fail fast on any command error (`-e`), unset variable (`-u`), or pipeline failure (`-o pipefail`).
- `[scripts/phase3_agy_gate.sh:ROOT_DIR]` and `[scripts/phase4_envelope_follower_gate.sh:ROOT_DIR]` — Both scripts resolve the workspace root as `$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)` and execute all commands from `$ROOT_DIR`.
- `[scripts/phase3_agy_gate.sh:command -v agy]` — `agy plugin validate plugins/netloom` is optional and skipped without error when `agy` is absent from `PATH`.
- `[scripts/phase4_envelope_follower_gate.sh:kicad-cli]` — Absence of `kicad-cli` does not fail the script or alter the `cargo test` invocations.
- `[scripts/phase3_agy_gate.sh:--locked]` and `[scripts/phase4_envelope_follower_gate.sh:--locked]` — All `cargo test` invocations pass `--locked` to enforce the existing `Cargo.lock`.
- `[scripts/phase3_agy_gate.sh:Darwin]` and `[scripts/phase4_envelope_follower_gate.sh:Darwin]` — The `netloom-gui` gate tests (`phase3_agy_gate`, `phase4_envelope_follower_gui_gate`) are executed only when `$(uname -s)` equals `"Darwin"`.

## Side Effects

- `[scripts/phase3_agy_gate.sh:cd "$ROOT_DIR"]` and `[scripts/phase4_envelope_follower_gate.sh:cd "$ROOT_DIR"]` — Change the shell working directory to the resolved repository root.
- `[scripts/phase3_agy_gate.sh:echo]` and `[scripts/phase4_envelope_follower_gate.sh:echo]` — Print `==>`-prefixed status and completion lines to stdout.
- `[scripts/phase3_agy_gate.sh:agy plugin validate]` — Spawns `agy plugin validate plugins/netloom` when `agy` is on `PATH`.
- `[scripts/phase4_envelope_follower_gate.sh:-x]` — Reads filesystem metadata/execute permission for `/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli`.
- `[scripts/phase3_agy_gate.sh:cargo test]` and `[scripts/phase4_envelope_follower_gate.sh:cargo test]` — Spawn `cargo test` subprocesses for `netloom-cli` and (on `Darwin`) `netloom-gui`, along with `dirname`, `pwd`, and `uname -s`.

## Verification

- Run workspace tests: `cargo test`
- Run Phase 3 AGY gate: `./scripts/phase3_agy_gate.sh`
- Run Phase 4 envelope follower gate: `./scripts/phase4_envelope_follower_gate.sh`
