# Three-File Circuit Workspace with Canonical YAML, Flattened Symbol Lockfile, and Derived In-Memory SQLite Projection

We persist a board as three distinct files — `<board>.circuit.yaml` for the canonical layout-free **Circuit**, `<board>.symbols.kicad_sym` as a committed sibling lockfile of flattened **Symbol Definitions**, and an optional `<board>.layout.yaml` sidecar for **Sheet Layout** — while keeping strongly typed Rust structs as the authoritative in-memory write model and syncing a derived `:memory:` Turso/SQLite read projection for SQL queries and multi-view filtering.

## Considered Options

- **Canonical JSON (`<board>.circuit.json`)**: 1:1 with `--json` IPC payloads, but too token-heavy for LLM inspection/authoring and noisier in `git diff`.
- **Custom circuit DSL as canonical source of truth**: Maximally compact for hand-authoring, but requires a custom parser, formatter, lossless GUI round-tripping, and awkward storage for UUIDs, **ERC Waivers**, and **Review Pins**.
- **Embedded Symbol Definitions inside `<board>.circuit.yaml` or live disk resolution**: Embedding bloats the circuit YAML with KiCad S-expression graphics; live-only resolution breaks offline/CI determinism when KiCad 10 is absent or library updates shift pinouts.
- **On-disk SQLite as canonical store (or `:memory:` SQLite as primary write store)**: Binary on-disk DBs are not git-diffable; mutating through SQL adds schema-sync friction for undo history and canonical YAML serialization.

## Consequences

- `<board>.circuit.yaml` stays compact, human- and LLM-readable, and free of symbol-graphics or 2D layout noise, while `<board>.layout.yaml` enforces [ADR-0001](./0001-layout-free-circuit-model.md) at the filesystem and `git diff` boundary.
- Opening, running **ERC**, and exporting `.net`/`.kicad_sch`/BOM work 100% offline without KiCad installed; `symbol.refresh` pulls library updates explicitly, and both project-local `.kicad_sym` files (including symbols manufactured from LCSC/EasyEDA models) and inline pin-only custom **Symbol Definitions** materialize cleanly into `<board>.symbols.kicad_sym`.
- Read-only `query <SQL>` and UI tables/BOM views query the synced `:memory:` Turso/SQLite projection without risking write-path invariant or undo divergence.
