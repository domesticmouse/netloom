# Netloom — Architecture Specification & Implementation Plan

**Status:** Build-ready handoff spec (Wayfinder destination for `domesticmouse/gpui-kit-exploration`)  
**Target Repository:** `domesticmouse/netloom` (new dedicated repository)  
**Target Platform (v1):** Native macOS desktop (`gpui-kit 1.0.0` / `gpui = "=0.3.0"`)  
**Canonical Domain Vocabulary:** [`GLOSSARY.md`](../GLOSSARY.md)  
**Architectural Decisions:** [`ADR-0001`](adr/0001-layout-free-circuit-model.md) · [`ADR-0002`](adr/0002-blocks-own-units-circuit-owns-components.md) · [`ADR-0003`](adr/0003-yaml-circuit-symbol-lockfile-and-sqlite-projection.md) · [`ADR-0004`](adr/0004-typed-command-surface-with-baml-style-cli.md) · [`ADR-0005`](adr/0005-rts-interactive-schematic-architecture.md)

---

## 1. Overview & North Star

**Netloom** is a deterministic, offline-capable, personal-tooling circuit-capture desktop app and CLI/MCP toolkit built in Rust on `gpui-kit` to replace Python/SKiDL scripts with an interactive, Antigravity (AGY)-drivable circuit-design and KiCad 10 handoff workflow.

### 1.1 Collaborative Loop (AGY Builds, Human Directs & Inspects)

Netloom v1 is designed around a tight human + AGY conversation loop rather than traditional manual CAD drafting:

1. **AGY builds and mutates the Circuit** via `netloom mcp` (or the `netloom` CLI): researching SMD parts on JLCPCB/LCSC (including fetching datasheets), adding THT part sourcing researched in the browser (e.g., StewMac, Tayda, Thonk, Mouser), instantiating **Components**, assigning **Units** to **Blocks**, wiring **Pins** to **Nets**, running **ERC**, and exporting KiCad 10 handoff artifacts.
2. **The human uses `netloom-gui` as a live visibility, layout-arrangement, and conversation canvas**: watching AGY's live atomic edits appear on a full-bleed KiCad 10 vector schematic (undoable in one `Cmd+Z`), arranging **Sheet Layout** by dragging/rotating **Units**, clicking to select a **Component**/**Unit**/**Pin** or illuminate a **Net**, and asking AGY in chat *"what is this highlighted component doing?"*
3. **Bidirectional visual steering**: AGY reads the human's live GUI selection via `viewport_state`, and steers the human's camera and highlights via `viewport_focus` and `viewport_highlight` across both the main schematic canvas and the corner minimap while explaining circuit stages.

### 1.2 North-Star Acceptance Benchmark

Repeatedly run the [`domesticmouse/EnvelopeFollower`](https://github.com/domesticmouse/EnvelopeFollower) tutorial end-to-end with **Netloom + AGY** replacing the SKiDL flow until the workflow is clean, repeatable, and produces KiCad 10 artifacts with **0 `kicad-cli sch erc` errors** and **100% netlist and DNP parity** against the reference design.

### 1.3 Standing Constraints & v1 Non-Goals

- **No in-app AI / LLM calls**: Zero API keys, prompt loops, or embedded MCP clients inside `netloom-core` or `netloom-gui`. AGY drives all AI externally via `netloom mcp` / `netloom` CLI.
- **Strictly native macOS in v1**: Built on `gpui-kit 1.0.0` + raw `gpui` primitives (no `gpui-component`, no WASM/web frontend in this spec; browser/WASM split-binary remains a separate future exploration per [`docs/research/wasm-split-binary-frontend.md`](research/wasm-split-binary-frontend.md)).
- **Viewport chrome invariant ([ADR-0005](adr/0005-rts-interactive-schematic-architecture.md))**: Full-bleed schematic canvas + floating HUD + popovers/overlay drawers. No permanent `DockArea` split panes and no raw YAML editor in v1.
- **Deferred out of v1**:
  - Manual GUI component placement picker, canvas pin-to-pin wire drawing, and inline HUD metadata editing (AGY performs mutations via MCP/CLI in v1).
  - Tabular **BOM & Sourcing Audit** `DataTable` overlay (tracked in [Add BOM & Sourcing Audit overlay screen (DataTable)](https://github.com/domesticmouse/gpui-kit-exploration/issues/14)).
  - PCB layout, copper routing, PCB silkscreen, front-panel artwork, and SPICE simulation (handled downstream in KiCad).

---

## 2. Workspace & Crate Architecture

The `domesticmouse/netloom` repository uses a three-crate Rust workspace plus an Antigravity plugin bundle:

```text
netloom/
├── Cargo.toml
├── crates/
│   ├── netloom-core/     # Pure domain model, 3-file persistence, :memory: SQLite projection,
│   │                     # ERC engine, KiCad 10 exporters, Request/Response protocol (serde + schemars).
│   │                     # ZERO gpui, ZERO tokio, ZERO rmcp, ZERO network I/O.
│   ├── netloom-gui/      # Native macOS app (binary `netloom-gui`) on gpui-kit 1.0.0.
│   │                     # RTS Interactive Schematic canvas, A* router, minimap, HUD/drawers,
│   │                     # AF_UNIX NDJSON server (async-net), FSEvents watcher (BLAKE3 hash).
│   │                     # ZERO tokio, ZERO rmcp, ZERO network I/O.
│   └── netloom-cli/      # Companion CLI binary (`netloom`): BAML-style CLI views,
│                         # dispatch_dual_mode() (AF_UNIX live IPC -> locked headless fallback),
│                         # network-optional parts lookup (`parts search`, `parts datasheet`),
│                         # and `netloom mcp` (isolates `rmcp` + `tokio` strictly to `mcp`).
├── plugins/
│   └── netloom/          # Antigravity plugin (plugin.json, .mcp.json, mcp_config.json,
│                         # assets/logo.svg, skills/netloom/SKILL.md)
├── scripts/              # Verification gate scripts (phase3_agy_gate.sh,
│                         # phase4_envelope_follower_gate.sh)
└── fixtures/
    ├── envelope-follower/      # Full 80-part Envelope Follower benchmark + golden/reference outputs
    └── envelope-follower-u1/   # 35-part Envelope Follower U1 Front-End Slice benchmark
```

### Runtime Topology

```text
                  ┌──────────────────────────────────────────────────────────┐
                  │                    Antigravity (AGY)                     │
                  └──────────────┬───────────────────────────┬───────────────┘
                                 │ MCP stdio (JSON-RPC 2.0)  │ Shell (CLI)
                                 ▼                           ▼
                       ┌───────────────────────────────────────────┐
                       │          netloom-cli (`netloom`)          │
                       │  • `netloom mcp` (rmcp + tokio)           │
                       │  • BAML-style CLI (`--output-preset`)     │
                       │  • `parts search` / `parts datasheet`     │
                       │           dispatch_dual_mode()            │
                       └─────────┬───────────────────────┬─────────┘
                                 │                       │
          GUI running (AF_UNIX   │                       │ GUI closed (sibling .lock
          NDJSON + ipc.lock)     │                       │ + atomic NamedTempFile)
                                 ▼                       ▼
                  ┌─────────────────────────┐  ┌─────────────────────────┐
                  │      netloom-gui        │  │      netloom-core       │
                  │  (gpui-kit, zero tokio) │  │  (pure offline engine)  │
                  │  • In-memory Circuit    │  │  • YAML + Lockfile I/O  │
                  │  • UndoHistory (Cmd+Z)  │  │  • :memory: SQLite      │
                  │  • Viewport state/focus │  │  • ERC + KiCad exports  │
                  └────────────┬────────────┘  └────────────┬────────────┘
                               │ FSEvents + BLAKE3          │
                               ▼                            ▼
                    <circuit>.circuit.yaml · <circuit>.symbols.kicad_sym · <circuit>.layout.yaml
```

---

## 3. Domain Model & Three-File Persistence

Per [ADR-0001](adr/0001-layout-free-circuit-model.md), [ADR-0002](adr/0002-blocks-own-units-circuit-owns-components.md), and [ADR-0003](adr/0003-yaml-circuit-symbol-lockfile-and-sqlite-projection.md), every board is stored as three sibling files (plus an optional local `datasheets/` cache):

| File | Purpose | Git Policy |
| --- | --- | --- |
| `<circuit>.circuit.yaml` | Canonical layout-free **Circuit**: **Blocks**, **Components** (eagerly owning **Units** and **Pins**), **Nets** / **Power Rails**, **ERC Waivers**, **Review Pins**, and multi-vendor sourcing metadata. | Committed (source of truth) |
| `<circuit>.symbols.kicad_sym` | Flattened KiCad 10 **Symbol Definition** lockfile. Guarantees 100% offline opening, rendering, **ERC**, and export without KiCad installed. Updated explicitly via `symbol_refresh`. | Committed (lockfile) |
| `<circuit>.layout.yaml` | Optional **Sheet Layout** sidecar keyed by entity IDs (**Unit** 2D coordinates & rotations, optional wire hints, optional **Review Pin** canvas anchors). Deleting or regenerating never changes electrical connectivity, **ERC**, or BOM. | Committed or regenerated |
| `datasheets/<id>.pdf` | Local datasheet PDFs downloaded via `parts_datasheet` (from LCSC) or saved from browser research, referenced by `sourcing.datasheet_path`. | Configurable (default `.gitignore`d or project-committed) |

### 3.1 Multi-Vendor Component Sourcing Schema

Each **Component** in `<circuit>.circuit.yaml` owns a structured `sourcing` block supporting both JLCPCB/LCSC SMD parts and manually sourced THT parts (e.g., StewMac, Tayda, Thonk, Mouser):

```yaml
components:
  - id: "cmp_01j..."
    refdes: "U1"
    symbol_id: "Amplifier_Operational:TL074"
    value: "TL074"
    footprint: "Package_SO:SOIC-14_3.9x8.7mm_P1.27mm"
    assembly_bucket: "extended_smd"   # basic_smd | extended_smd | manual_tht | dnp
    sourcing:
      lcsc: "C6972"                   # Optional LCSC part number (required by ERC for SMD buckets)
      mpn: "TL074CDR"                 # Manufacturer part number
      manufacturer: "Texas Instruments"
      vendor: "LCSC"                  # e.g., LCSC, JLCPCB, Tayda, StewMac, Thonk, Mouser
      vendor_sku: "C6972"             # Vendor-specific SKU
      product_url: "https://www.lcsc.com/product-detail/C6972.html"
      datasheet_url: "https://datasheet.lcsc.com/..."
      datasheet_path: "datasheets/C6972.pdf"
      notes: "Quad JFET op-amp; 5 units (A-D amps + E power)"
    units:
      - unit_number: 1
        block: "input_preamp"
      # ...
```

- **SMD buckets (`basic_smd`, `extended_smd`)**: Populated via `parts_search` + `parts_datasheet`; **ERC** warns/errors if `lcsc` or `footprint` is missing.
- **THT / external-vendor bucket (`manual_tht`)**: Populated by AGY via `batch` after researching components in the browser (e.g., jacks, pots, switches from StewMac/Tayda); excluded from the JLCPCB SMD assembly BOM while remaining visible in `describe`, `query`, and the GUI Part Details HUD.
- **DNP bucket (`dnp`)**: Excluded from BOM and marked `exclude_from_bom` / `dnp` in KiCad 10 `.kicad_sch` export.

### 3.2 Derived In-Memory SQLite Read Projection

`netloom-core` keeps strongly typed Rust structs as the sole authoritative write model (for clean `UndoHistory` and deterministic YAML serialization) and maintains a derived `:memory:` bundled SQLite (`rusqlite`, [`crates/netloom-core/src/projection.rs`](../crates/netloom-core/src/projection.rs)) projection (`blocks`, `components`, `units`, `pins`, `nets`, `erc_waivers`, `review_pins`, `sourcing`) synced on load and mutation to serve read-only `query <SQL>` calls.

---

## 4. Core Command Surface, Dual-Mode IPC & CLI

Per [ADR-0004](adr/0004-typed-command-surface-with-baml-style-cli.md) and [`docs/research/gpui-ipc-and-dual-mode.md`](research/gpui-ipc-and-dual-mode.md):

### 4.1 Uniform Protocol Envelope

All commands and queries serialize through `netloom-core`'s `Request` / `Response` types (`serde` + `schemars::JsonSchema`):

- **Addressing**: Dual UUID-or-name addressing (e.g., `"U1"` or `"cmp_01j..."`, `"U1.3"`, `"PRE"`, `"input_preamp"`).
- **Optimistic concurrency**: Atomic `batch` mutations accept `expected_revision` and fail cleanly with `CONFLICT` if the document advanced concurrently.
- **Response metadata**: Every response carries `{ mode: "ipc" | "headless", revision: u64, dirty: bool }`.

### 4.2 Dual-Mode Execution Semantics

| Aspect | Live GUI Mode (`AF_UNIX` NDJSON) | Headless Mode (GUI Closed) |
| --- | --- | --- |
| **Transport** | Single-instance macOS `AF_UNIX` socket + sibling `ipc.lock` (`File::try_lock()`), bridged to GPUI GCD main thread via `async_channel` + `oneshot`. | Direct `netloom-core` execution guarded by sibling `<circuit>.circuit.yaml.lock` (`File::lock()` / `lock_shared()`). |
| **Write & Undo** | Applies in-memory as **one undoable `Cmd+Z` step**, re-routes affected wires, updates minimap, calls `cx.notify()`, and marks document **dirty**. | Applies in-memory and writes atomically (`NamedTempFile::new_in` + `F_FULLFSYNC` + `persist`) immediately. |
| **Persistence** | Saved on `Cmd+S`, `save` command/tool, or CLI `--save`. | Always saved on mutation. |
| **Viewport ops** | Live (`viewport_state`, `viewport_focus`, `viewport_highlight`). | Returns non-fatal `{ status: "gui_not_running" }`. |
| **External disk edits** | `notify-debouncer-mini` (FSEvents) + `BLAKE3` content-hash check ignores self-writes, auto-reloads clean docs, surfaces non-destructive conflict banner if dirty. | N/A |

### 4.3 BAML-Style CLI (`netloom`)

Supports global flags `--circuit <path>` (default `main.circuit.yaml`), `--output-preset auto|human|agent` (auto-detecting TTY vs. non-TTY), `--output-format text|json|jsonl`, `--headless`, and `--ipc-socket <path>` ([`crates/netloom-cli/src/cli.rs`](../crates/netloom-cli/src/cli.rs)):

- `netloom describe [--search <term>]` — compact progressive-discovery summary of **Blocks**, **Components**, **Nets**, **Sourcing**, and **Review Pins**.
- `netloom query "<SQL>"` — read-only SQL against the derived `:memory:` SQLite projection.
- `netloom check [--diagnostic-format compact|json]` — deterministic **ERC** report.
- `netloom batch [--file <json> | --stdin] [--expected-revision <n>] [--save]` — atomic multi-operation mutation.
- `netloom save` — persist dirty GUI document to disk.
- `netloom export [--net] [--sch] [--bom] [--out-dir <dir>]` — KiCad 10 handoff export.
- `netloom symbol refresh [--kicad-lib-dir <dir>]` — refresh flattened `<circuit>.symbols.kicad_sym` lockfile.
- `netloom review-pin add|reply|resolve ...` — manage **Review Pins**.
- `netloom parts search <query> [--basic-only] [--limit <n>]` — JLCPCB/LCSC catalog search.
- `netloom parts datasheet <lcsc-id> [--out-dir datasheets]` — fetch & cache LCSC datasheet PDF.
- `netloom viewport state | focus <target> | highlight <targets...> | clear` — inspect or steer the live GUI canvas.
- `netloom mcp` — start the `rmcp` stdio MCP server.

---

## 5. Bidirectional MCP Server (`netloom mcp`) & Antigravity Plugin

### 5.1 `rmcp` Server Contract

`netloom mcp` uses the official Rust MCP SDK (`rmcp` with `["server", "macros", "transport-io"]`) over `stdio`:

- **Framing**: Newline-delimited JSON-RPC 2.0 on `stdin`/`stdout`.
- **Strict `stdout` purity**: All logging (`tracing_subscriber`) writes exclusively to `stderr`.
- **Structured outputs**: Every tool returns `CallToolResult` with concise LLM-readable `content` text, `schemars`-backed `structuredContent`, and `isError: true` on domain/validation failures (distinct from JSON-RPC transport errors).
- **Dual-mode routing**: Every tool calls the exact same `dispatch_dual_mode()` function as the CLI — updating the live GUI when open and falling back seamlessly to locked offline disk execution when closed.

### 5.2 MCP Tool Catalog

| MCP Tool | Direction / Role | Live GUI Behavior | Headless Fallback |
| --- | --- | --- | --- |
| `describe` | Read (discovery) | Reads live in-memory **Circuit** | Reads `.circuit.yaml` from disk |
| `query` | Read (SQL) | Queries live `:memory:` SQLite projection | Builds `:memory:` projection from disk |
| `check` | Read (**ERC**) | Runs deterministic **ERC** on live state | Runs **ERC** on disk state |
| `batch` | Write (atomic) | Mutates in-memory (1 `Cmd+Z` step), re-routes, marks dirty | Mutates + atomic save under `.lock` |
| `save` | Persistence | Atomic save + clears dirty flag | No-op (`already_saved`) |
| `export` | Handoff | Exports `.net` / `.kicad_sch` / BOM from live state | Exports from disk state |
| `review_pin` | Collaboration | Creates/replies/resolves **Review Pin** + updates drawer | Persists **Review Pin** to disk |
| `symbol_refresh` | Library sync | Refreshes `.symbols.kicad_sym` + re-renders canvas | Refreshes lockfile on disk |
| `parts_search` | Sourcing (network) | Queries JLCPCB/LCSC catalog; returns structured matches | Same |
| `parts_datasheet` | Sourcing (network) | Downloads LCSC PDF to `datasheets/<lcsc>.pdf`; returns path + URL | Same |
| `viewport_state` | **GUI → AGY** | Returns selected **Component**/**Unit**/**Pin**, illuminated **Net**, active **Block**/drawer, camera bounds, open **Review Pin** | Returns `{ status: "gui_not_running" }` |
| `viewport_focus` | **AGY → GUI** | Smoothly pans/zooms camera to target **Component**/**Unit**/**Block**/**Net** | Returns `{ status: "gui_not_running" }` |
| `viewport_highlight` | **AGY → GUI** | Illuminates target **Component**(s)/**Unit**(s)/**Net**(s) on canvas + minimap (or clears highlight) | Returns `{ status: "gui_not_running" }` |

### 5.3 Antigravity Plugin (`plugins/netloom/`)

Packaged as an Antigravity plugin containing:

1. **`.mcp.json`**: Registers `netloom mcp` as a local `stdio` MCP server.
2. **`skills/netloom/SKILL.md`**: Instructs AGY on the Netloom workflow:
   - When the user asks about *"this"*, *"the selected part"*, or *"the highlighted component/net"*, call `viewport_state` first instead of asking for a reference designator.
   - Before mutating, call `describe` (with `search`) or `query` to ground entity IDs, names, and current `revision`.
   - Group related edits (e.g., adding a functional stage) into a single atomic `batch` with `expected_revision` so the human can review or `Cmd+Z` the stage in one step.
   - When explaining how a stage works, call `viewport_focus` and `viewport_highlight` to illuminate the relevant **Components** and **Nets** on the live schematic and minimap.
   - Use `parts_search` and `parts_datasheet` for JLCPCB/LCSC SMD parts; when researching THT parts (StewMac, Tayda, etc.) in the browser, persist the discovered `vendor`, `vendor_sku`, `product_url`, `datasheet_url`, and pinout `notes` via `batch`.
   - Run `check` and resolve all **ERC** errors (or record explicit **ERC Waivers** with rationale) before calling `export`.

---

## 6. RTS Interactive Schematic GUI (`netloom-gui`)

Ported and hardened from [Prototype D: RTS Interactive Schematic](https://github.com/domesticmouse/gpui-kit-exploration/issues/13) (`proto/rts-schematic`) per [ADR-0005](adr/0005-rts-interactive-schematic-architecture.md):

### 6.1 Full-Bleed Canvas & Vector Rendering
- Pure-Rust KiCad 10 `.kicad_sym` parser and vector renderer painted via `gpui::canvas`, including:
  - Symbol body polylines, arcs, circles, rectangles, and unit geometry (handling symbol `extends` inheritance such as `TL074` → `LM2902`).
  - **Pin numbers AND Pin names** (fixing op-amp `+` / `-` markers and IC pin function labels).
  - **Power Rail** symbols (`+12V`, `-12V`, `GND`, etc.) and **No-Connect** (`×`) markers.
- Cached obstacle-avoiding orthogonal A* wire router (strict no-overlap routing with cached path re-tessellation on layout changes).
- Native trackpad pinch-to-zoom (`on_pinch`), pan, drag-move **Units** (with grouped move support), and `R` rotate — updating `<circuit>.layout.yaml` without touching `<circuit>.circuit.yaml`.

### 6.2 RTS Navigation & Bidirectional Highlighting
- **Corner minimap**: Live scaled schematic overview with draggable viewport rectangle and synchronized **Net** / **Component** illumination.
- **Click-to-select & click-to-illuminate**: Clicking a **Component**/**Unit**/**Pin** selects it (updating `viewport_state` for AGY and populating the Part Details HUD); clicking a **Net** illuminates all segments and pins across both main canvas and minimap while dimming unrelated clutter.
- **AGY visual steering**: `viewport_focus` and `viewport_highlight` animate/update the camera and highlight state directly on the canvas and minimap.

### 6.3 Floating HUD, Palette & Overlay Drawers
- **Occluded Floating Part Details HUD**: Displays refdes, value, footprint, **Block**, **Assembly Bucket**, connected **Pins**/**Nets**, and full multi-vendor sourcing (`lcsc`, `vendor`, `vendor_sku`, clickable `product_url`, one-click open local `datasheet_path`, and `notes`).
- **`Cmd+K` Command Palette (`gpui-kit` `Command`)**: Fuzzy jump to any **Component**, **Unit**, **Block**, or **Net**; toggle **ERC** / **Review Pins** drawers; trigger KiCad 10 export; switch themes.
- **Slide-over **ERC** & **Review Pins** Drawers**: Non-intrusive overlays (zero permanent `DockArea` splits) to inspect **ERC Diagnostics**, record **ERC Waivers**, create/reply/resolve **Review Pins**, and click any entry to focus its target on the canvas.
- **Keyboard shortcuts** ([`crates/netloom-gui/src/app.rs`](../crates/netloom-gui/src/app.rs)): `Cmd+Z` / `Cmd+Shift+Z` (undo/redo including live AGY `batch` edits), `Cmd+S` (save), `Cmd+E` (export), `Cmd+K` (palette), `Cmd+0` / `F` (fit view), `Cmd+=` / `Cmd+-` (or `=` / `+` / `-`, zoom in/out), `Cmd+Shift+E` (ERC drawer), `Cmd+Shift+R` (Review Pins drawer), `Cmd+Shift+T` (toggle theme), `R` (rotate selected unit), `Esc` (dismiss draft/drawer or clear selection/highlight), `Cmd+Q` (quit).

---

## 7. KiCad 10 Handoff Contracts

Grounded in [`docs/research/skidl-workflow-and-kicad-handoff.md`](research/skidl-workflow-and-kicad-handoff.md):

1. **KiCad 10 Netlist (`.net`, version E)**:
   - Deterministic S-expression netlist emitted directly from the layout-free **Circuit** (`components`, `libparts`, `libraries`, `nets`) with 100% pin/net fidelity and **Assembly Bucket** fabrication attributes.
2. **KiCad 10 Schematic (`.kicad_sch`)**:
   - Embeds flattened `lib_symbols` from `<circuit>.symbols.kicad_sym` (no external library lookup required).
   - Places **Units** using `<circuit>.layout.yaml` coordinates/rotations when present, with a deterministic grid/block auto-layout fallback when absent.
   - Emits isolated `PWR_FLAG` symbols on externally driven **Power Rails**, explicit `no_connect` markers on **No-Connect** pins, and `dnp` / `exclude_from_bom` flags driven by **Assembly Bucket**.
   - **Verification invariant**: `kicad-cli sch erc` exits with **0 errors**, and `kicad-cli sch export netlist` matches the direct `.net` output with **100% netlist and DNP parity**.
3. **JLCPCB BOM CSV**:
   - Exact 4-column format: `Comment,Designator,Footprint,LCSC Part #`.
   - Includes `Basic SMD` and `Extended SMD` **Components** only (grouped by value + footprint + LCSC part #); excludes `Manual THT` and `DNP`.

---

## 8. Phased Implementation Plan & Verification Gates

Build `domesticmouse/netloom` in four vertical-slice phases so the `EnvelopeFollower` tutorial can be driven by AGY as early as possible:

### Phase 1 — Core Domain, 3-File Persistence, ERC & Headless CLI
- **Crates**: `netloom-core`, `netloom-cli` (headless mode + parts lookup).
- **Deliverables**:
  - Layout-free **Circuit** model, multi-vendor sourcing schema, `<circuit>.circuit.yaml` + `<circuit>.symbols.kicad_sym` + `<circuit>.layout.yaml` persistence with atomic writes and sibling `.lock` locking.
  - Derived `:memory:` SQLite read projection (`query <SQL>`).
  - Deterministic **ERC** engine (floating pins, undriven **Power Rails**, pin electrical type conflicts, missing SMD LCSC/footprint, unused multi-unit IC **Units**) + **ERC Waivers** + **Review Pins**.
  - BAML-style CLI (`describe`, `query`, `check`, `batch` with `expected_revision`, `symbol refresh`, `review-pin`, `parts search` for JLCPCB/LCSC, `parts datasheet` downloading to `datasheets/`).
- **Verification Gate**: Automated unit/integration tests + headless CLI script constructs the 35-part Envelope Follower U1 Front-End Slice from scratch with 0 **ERC** errors and round-trips cleanly through YAML and SQLite.

### Phase 2 — Native RTS Interactive Schematic GUI & Live `AF_UNIX` IPC
- **Crates**: `netloom-gui`, live IPC client in `netloom-cli`.
- **Deliverables**:
  - Port and harden `proto/rts-schematic` on `gpui-kit 1.0.0`: full-bleed `.kicad_sym` vector canvas with **Pin** names (including op-amp `+`/`-`), **Power Rail** symbols, **No-Connect** `×` markers, cached A* orthogonal router, corner minimap, net illumination, drag-move, `R` rotate, `Cmd+K` palette, occluded Part Details HUD (showing multi-vendor sourcing + one-click local datasheet open), and **ERC** / **Review Pin** overlay drawers.
  - Single-instance `AF_UNIX` NDJSON IPC server (`async-net` + `ipc.lock` + `async_channel`/`oneshot`, zero `tokio`) with single-step `Cmd+Z` undo for live `batch` edits and dirty-state tracking.
  - FSEvents file watcher (`notify-debouncer-mini`) with `BLAKE3` content-hash self-write suppression.
- **Verification Gate**: Automated CLI ↔ GUI live round-trip test ([`crates/netloom-gui/tests/live_ipc_roundtrip.rs`](../crates/netloom-gui/tests/live_ipc_roundtrip.rs)) verifying live mutation, canvas/minimap refresh, single-step `Cmd+Z` undo, and clean interactive layout/inspection on the 35-part U1 benchmark.

### Phase 3 — Bidirectional `netloom mcp` & Antigravity Plugin
- **Crates / Assets**: `netloom mcp` subcommand in `netloom-cli` (`rmcp` + `tokio`), `plugins/netloom/` (`.mcp.json` + `skills/netloom/SKILL.md`).
- **Deliverables**:
  - Full `rmcp` stdio MCP server routing all 13 tools (`describe`, `query`, `check`, `batch`, `save`, `export`, `review_pin`, `symbol_refresh`, `parts_search`, `parts_datasheet`, `viewport_state`, `viewport_focus`, `viewport_highlight`) through `dispatch_dual_mode()`.
  - Live GUI ↔ AGY bidirectional loop: `viewport_state` exposes live selection/highlight; `viewport_focus` and `viewport_highlight` steer the camera and highlight **Components**/**Nets** across canvas and minimap; headless mode returns clean `gui_not_running` on viewport tools.
  - Antigravity plugin installed and tested locally.
- **Verification Gate**: End-to-end live AGY conversation test — AGY builds an `EnvelopeFollower` stage live in `netloom-gui`, uses `parts_search`/`parts_datasheet` for SMD parts and records browser-researched THT sourcing, illuminates parts with `viewport_highlight` while explaining the stage, the human moves and clicks a component and asks *"what is this highlighted component doing?"*, and AGY reads `viewport_state` to answer accurately.

### Phase 4 — KiCad 10 Handoff Exporters & Full `EnvelopeFollower` Tutorial Parity
- **Crates**: Exporters in `netloom-core`, wired into CLI, MCP, and GUI (`Cmd+E` / `Cmd+K`).
- **Deliverables**:
  - Deterministic KiCad 10 `.net` (version E) exporter.
  - Flattened `.kicad_sch` exporter honoring `<circuit>.layout.yaml` with auto-layout fallback and isolated `PWR_FLAG` generation.
  - 4-column JLCPCB BOM CSV exporter filtered by **Assembly Bucket**.
- **Verification Gate**: Complete end-to-end run of the [`domesticmouse/EnvelopeFollower`](https://github.com/domesticmouse/EnvelopeFollower) tutorial replacing SKiDL with **Netloom + AGY**, verified by `kicad-cli sch erc` (0 errors) and 100% netlist/DNP/BOM parity.

---

## 9. Post-v1 Backlog & References

### Post-v1 Backlog
- **BOM & Sourcing Audit overlay**: Bring over Prototype A's `gpui-kit` `DataTable` view as a toggleable overlay drawer ([Add BOM & Sourcing Audit overlay screen (DataTable)](https://github.com/domesticmouse/gpui-kit-exploration/issues/14)).
- **Manual GUI authoring**: Interactive component placement picker, canvas pin-to-pin wire drawing, and inline HUD metadata editing.
- **Web / WASM split-binary exploration**: Future separate exploration of compiling `gpui-kit` UI to `wasm32` served by a local CLI server ([`docs/research/wasm-split-binary-frontend.md`](research/wasm-split-binary-frontend.md)).

### Supporting Artifacts in `gpui-kit-exploration`
- **Research**: [`gpui-kit-capabilities.md`](research/gpui-kit-capabilities.md), [`gpui-ipc-and-dual-mode.md`](research/gpui-ipc-and-dual-mode.md), [`skidl-workflow-and-kicad-handoff.md`](research/skidl-workflow-and-kicad-handoff.md)
- **Throwaway Reference Branches** (not merged to `main`): `proto/base` (`9f7b605`), `proto/rts-schematic` (`1190e50`, winning Prototype D backbone), `proto/workbench` (`74071ef`, Prototype A reference for deferred BOM `DataTable`)
