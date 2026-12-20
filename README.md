# Netloom Blueprint

A native macOS circuit-capture desktop app (`netloom-gui`), companion CLI (`netloom`), and bidirectional `rmcp` MCP server (`netloom mcp`) built on [`gpui-kit`](https://crates.io/crates/gpui-kit) for Antigravity (AGY)-driven schematic design and deterministic KiCad 10 handoff.

## System Overview

Netloom is a four-crate Rust workspace (`Cargo.toml`, edition 2024) separating layout-free electrical circuit modeling (`netloom-core`) and compile-time build identity (`netloom-build-info`) from the dual-mode CLI/MCP interface (`netloom-cli`) and the native macOS GPUI interactive schematic editor (`netloom-gui`). Board state is persisted as three sibling files (`*.circuit.yaml`, `*.layout.yaml`, `*.symbols.kicad_sym`) coordinated via OS advisory locks and an in-memory read-only SQLite projection, while live agent/CLI commands communicate with a running `netloom-gui` instance over a single-instance `AF_UNIX` NDJSON socket with headless disk fallback.

### Architecture & Origin

Netloom grew out of the architecture research and throwaway prototype evaluations in **[domesticmouse/gpui-kit-exploration](https://github.com/domesticmouse/gpui-kit-exploration)** (including the winning `proto/rts-schematic` prototype branch).

- **Circuit-to-Module Tutorial**: [`./TUTORIAL.md`](./TUTORIAL.md) — End-to-end walkthrough from a clean project and a circuit diagram to KiCad 10 handoff
- **Architecture Specification & Phased Plan**: [`./docs/spec.md`](./docs/spec.md)
- **Domain Glossary**: [`./GLOSSARY.md`](./GLOSSARY.md)
- **Architectural Decision Records**: `./docs/adr/`
- **Background Research**: `./docs/research/`
- **Agent Plugin Skill**: [`./plugins/netloom/skills/netloom/SKILL.md`](./plugins/netloom/skills/netloom/SKILL.md)

## Subdirectories & System Boundaries

- `crates`: [./crates/README.md](./crates/README.md) — Rust workspace crates (`netloom-build-info`, `netloom-core`, `netloom-cli`, `netloom-gui`) implementing shared build identity, the electrical domain model, command engine, ERC, KiCad 10 / JLCPCB exporters, dual-mode CLI & stdio MCP server, and native macOS GPUI schematic editor.
- `docs`: [`./docs/spec.md`](./docs/spec.md) — Architecture specification, ADRs (`./docs/adr/`), design documents (`./docs/designs/`), agent guides (`./docs/agents/`), and background research (`./docs/research/`).
- `fixtures`: [./fixtures/envelope-follower/README.md](./fixtures/envelope-follower/README.md), [./fixtures/envelope-follower-u1/README.md](./fixtures/envelope-follower-u1/README.md) — Committed 80-part and 35-part Envelope Follower benchmark circuits, flattened symbol lockfiles, and golden/reference KiCad 10 & JLCPCB BOM artifacts.
- `plugins`: [./plugins/netloom/README.md](./plugins/netloom/README.md) — Antigravity plugin bundle (`plugin.json`, `.mcp.json`, `mcp_config.json`, `assets/logo.svg`, and `skills/netloom/SKILL.md`).
- `scripts`: [./scripts/README.md](./scripts/README.md) — Shell gate scripts (`phase3_agy_gate.sh`, `phase4_envelope_follower_gate.sh`) running `--locked` Rust integration tests for `netloom-cli` and (on macOS `Darwin`) `netloom-gui`, plus optional `agy` plugin validation and `kicad-cli` presence checks.

## Global Invariants

- **Workspace Safety & Lints**: `Cargo.toml` enforces `unsafe_code = "forbid"` across all workspace crates (`netloom-build-info`, `netloom-core`, `netloom-cli`, `netloom-gui`).
- **Layout-Free Circuit vs. Sidecar Layout Separation**: `netloom-core` keeps electrical connectivity in `Circuit` (`schema_version = 1`, [`crates/netloom-core/src/model/mod.rs`](./crates/netloom-core/src/model/mod.rs)) and 2D sheet placements in a separate optional `SheetLayout` (`schema_version = 1`, [`crates/netloom-core/src/model/layout.rs`](./crates/netloom-core/src/model/layout.rs)), with `1.27 mm` schematic grid snapping and `-0.0` normalized to `0.0` in both `netloom-core` schematic export and `netloom-gui` geometry.
- **Transactional Optimistic Concurrency & Determinism**: `Request::Batch` ([`crates/netloom-core/src/engine.rs`](./crates/netloom-core/src/engine.rs)) enforces `expected_revision` and atomic clone-and-commit with `revision += 1`; ERC diagnostics ([`crates/netloom-core/src/erc.rs`](./crates/netloom-core/src/erc.rs)), KiCad 10 `.kicad_sym` / `.net` / `.kicad_sch` outputs, and JLCPCB BOM CSV exports ([`crates/netloom-core/src/export.rs`](./crates/netloom-core/src/export.rs)) are deterministically ordered.
- **Advisory-Locked Atomic Persistence & Conflict Protection**: `CircuitStore` ([`crates/netloom-core/src/persistence.rs`](./crates/netloom-core/src/persistence.rs)) locks a persistent, never-unlinked `.circuit.yaml.lock` file and writes via `NamedTempFile` + `flush` + `sync_all` + atomic rename; `netloom-gui` ([`crates/netloom-gui/src/session.rs`](./crates/netloom-gui/src/session.rs), [`crates/netloom-gui/src/watcher.rs`](./crates/netloom-gui/src/watcher.rs)) reads all three sibling files under a shared advisory lock, hashes with BLAKE3, and records an `ExternalConflict` instead of overwriting dirty local edits.
- **Read-Only SQL Projection**: `CircuitProjection` ([`crates/netloom-core/src/projection.rs`](./crates/netloom-core/src/projection.rs)) enforces `PRAGMA query_only = ON` at rest and rejects non-read-only or multi-statement SQL with `CoreError::ReadOnly`.
- **Single-Instance AF_UNIX IPC & Dual-Mode Fallback**: `AF_UNIX` socket paths must be strictly `< 104` bytes ([`crates/netloom-core/src/ipc.rs`](./crates/netloom-core/src/ipc.rs)); `netloom-gui` ([`crates/netloom-gui/src/ipc.rs`](./crates/netloom-gui/src/ipc.rs)) guards socket binding with a non-blocking exclusive `ipc.lock` (`0o700` dir, `0o600` socket) and rejects mismatched board paths with `ErrorCode::CircuitMismatch`; `netloom-cli` ([`crates/netloom-cli/src/dispatch.rs`](./crates/netloom-cli/src/dispatch.rs)) falls back to headless execution only on `NotFound`, `ConnectionRefused`, or `CircuitMismatch`.
- **MCP Stdout Purity**: `netloom mcp` ([`crates/netloom-cli/src/mcp.rs`](./crates/netloom-cli/src/mcp.rs)) restricts tracing logs to `stderr` so `stdout` carries exclusively JSON-RPC 2.0 traffic over `rmcp::transport::stdio()`.

## Global Side Effects

- **Disk Persistence & Exports**: Creates parent directories, acquires OS advisory locks on `.circuit.yaml.lock`, reads/atomically writes `*.circuit.yaml`, `*.layout.yaml`, and `*.symbols.kicad_sym`, writes KiCad `.net`/`.kicad_sch` and JLCPCB BOM CSV artifacts, and caches downloaded datasheet PDFs atomically (`<out_dir>/<lcsc>.pdf`).
- **IPC & OS File Watching**: Creates/locks/unlinks `AF_UNIX` sockets and `ipc.lock` files; registers debounced OS filesystem watchers (`notify_debouncer_mini`) in `netloom-gui`.
- **Network & Subprocesses**: `netloom-cli` performs synchronous HTTP(S) queries against JLCPCB/`jlcsearch` APIs and downloads datasheet PDFs (capped at 50 MiB); `netloom-gui` launches local datasheets and validated `http://`/`https://` URLs on a dedicated `"netloom-open"` OS thread via the cross-platform `open` crate (`open::that_detached` on Windows, `open::commands` on Unix); `scripts/` spawns `cargo test` and optionally `agy plugin validate`.
- **Environment & Process I/O**: Reads `NETLOOM_IPC_SOCKET`, `NETLOOM_JLCPCB_API_URL`, `NETLOOM_JLCSEARCH_API_URL`, `XDG_RUNTIME_DIR`, `HOME`, `USER`, and `RUST_LOG`; writes formatted responses or JSON-RPC to `stdout` and diagnostics/logs to `stderr`.

## System Verification

- Run: `cargo test`

### Git Hooks

Enable the tracked Git hooks (formatting check on `pre-commit`, workspace test suite on `pre-push`):

```sh
git config core.hooksPath .githooks
```

## License

Licensed under the Apache License, Version 2.0. See [`LICENSE`](./LICENSE) for details.

## Disclaimer

This is not an officially supported Google product.
