# crates

## Overview

Workspace crates for Netloom (`Cargo.toml` workspace members). All build-identity plumbing, circuit domain modeling, protocol execution, ERC checking, KiCad/JLCPCB exporting, CLI/MCP interfacing, and native GPUI desktop rendering live across these four Rust crates.

## Subdirectories & Boundaries

- `netloom-build-info`: [./netloom-build-info/README.md](./netloom-build-info/README.md) — Zero-dependency leaf crate providing compile-time `DISPLAY_VERSION` (`"<version> (<short_sha>)"`) shared by `netloom-cli` and `netloom-gui` without invalidating `netloom-core` on commits.
- `netloom-core`: [./netloom-core/README.md](./netloom-core/README.md) — Core library crate implementing the layout-free `Circuit` and sidecar `SheetLayout` models, KiCad 10 `.kicad_sym` parser/flattener/resolver, typed command/IPC protocol, transactional command engine, deterministic ERC engine, KiCad 10 `.net`/`.kicad_sch` and JLCPCB BOM CSV exporters, advisory-locked atomic board persistence, `:memory:` SQLite projection, AF_UNIX IPC path helpers, and viewport target resolution.
- `netloom-cli`: [./netloom-cli/README.md](./netloom-cli/README.md) — `netloom` binary crate implementing the `clap` CLI, dual-mode AF_UNIX IPC / headless disk dispatcher, stdio MCP server, synchronous JLCPCB/`jlcsearch` parts and PDF datasheet client, and Human/Agent text/JSON/JSONL formatters.
- `netloom-gui`: [./netloom-gui/README.md](./netloom-gui/README.md) — Native macOS GPUI desktop application and library crate implementing KiCad 10 vector geometry/tessellation, snapped `SheetLayout` state, incremental cached orthogonal A* wire routing, `SceneCache` and hit-testing, camera projection, schematic canvas/minimap/overlay painters, selection/focus/palette/HUD/drawers, unified undo/redo `DocumentSession`, debounced BLAKE3 file watching, and single-instance AF_UNIX NDJSON IPC server.
