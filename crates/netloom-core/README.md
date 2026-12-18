# netloom-core

## Overview
Core library crate (`netloom-core`) for Netloom, housing the layout-free electrical circuit model, KiCad 10 symbol lockfile engine, transactional command/protocol processor, deterministic ERC engine, KiCad 10 and JLCPCB exporters, atomic board persistence, and read-only `:memory:` SQLite projection.

## Subdirectories & Boundaries
- `src`: [./src/README.md](./src/README.md) — Core Rust library implementation (domain model, symbol library, command engine, protocol, ERC, KiCad/JLCPCB exporters, persistence, SQLite projection, IPC, and viewport targeting).
