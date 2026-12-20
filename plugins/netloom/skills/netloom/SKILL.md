---
name: netloom
description: >-
  Collaborative circuit-capture workflow for Netloom via `netloom mcp` and live `netloom-gui`.
  Use when designing or editing a Circuit, answering questions about a selected or highlighted
  Component or Net in `netloom-gui`, searching JLCPCB/LCSC SMD parts or recording THT sourcing,
  steering viewport focus and highlights while explaining stages, managing Review Pins, running
  ERC, or preparing KiCad 10 handoff exports.
---

# Netloom Collaborative Circuit Workflow

Drive `netloom mcp` alongside a live `netloom-gui` window (or seamlessly headless when the GUI is closed) so the human directs, arranges **Sheet Layout**, and inspects while you construct, source, validate, and explain the **Circuit**.

## 0. Bootstrap a New Circuit (When Starting from Scratch)

When creating a new **Circuit** that does not yet exist on disk:

1. Call `init` with an absolute `circuit` path (in shared long-lived MCP sessions, omitting `circuit` targets the server's startup CWD) to create `<circuit>.circuit.yaml` and `<circuit>.symbols.kicad_sym` locally.
2. If `init` returns `CONFLICT` due to pre-existing sibling files (`.symbols.kicad_sym` or `.layout.yaml`), re-run `init` with `adopt: true` to preserve them.
3. Calling `symbol_refresh` before `init` on a new path also auto-initializes `<circuit>.circuit.yaml` once symbol resolution succeeds.

**Done when:** `<circuit>.circuit.yaml` and `<circuit>.symbols.kicad_sym` exist on disk and `describe` succeeds.

## 1. Inspect Live Context First

When the human asks about *"this"*, *"the selected component"*, *"the highlighted component/net"*, or anything currently visible in `netloom-gui`:

1. Call `viewport_state` immediately instead of asking for a reference designator.
2. Read the returned selected **Component**/**Unit**/**Pin**, illuminated **Net**, active **Block**, open **Review Pin**, and camera bounds.
3. Follow up with `describe` (filtered via `search`) or `query` to inspect connected **Pins**, **Nets**, **Assembly Bucket**, and sourcing metadata, then answer directly.

If `viewport_state` returns `{ status: "gui_not_running" }`, treat it as a normal headless state and ground context via `describe` or `query`.

**Done when:** Every entity referenced in your answer is grounded in `viewport_state`, `describe`, or `query` output.

## 2. Ground IDs and Revision Before Mutating

Before calling `batch`:

1. Call `describe` (with `search` for targeted lookups) or `query` (read-only SQL against `blocks`, `components`, `units`, `pins`, `nets`, `erc_waivers`, `review_pins`, `sourcing`).
2. Record the exact entity IDs/names and the current `meta.revision`.
3. If the stage requires new KiCad **Symbol Definitions** not yet in `<circuit>.symbols.kicad_sym`, call `symbol_refresh` first so **Component** instantiation eagerly populates all **Units** and **Pins**.

**Done when:** Every target **Block**, **Component**, **Unit**, **Pin**, **Net**, and `expected_revision` in the planned `batch` is verified against live state.

## 3. Apply Stage Edits in One Atomic Batch

Group all edits for a logical stage or change (adding a **Block**, instantiating **Components**, assigning **Units** to **Blocks**, adding **Nets** / **Power Rails**, connecting **Pins**, and marking intentional **No-Connect** pins) into a single `batch` call:

1. Pass `expected_revision` equal to the grounded `meta.revision`.
2. In live `netloom-gui` mode, the entire `batch` lands as one atomic, single-step `Cmd+Z` undo entry, re-routes affected connections, and marks the document dirty.
3. If `batch` returns `CONFLICT`, re-read `describe` to obtain the new `revision`, reconcile changes, and retry cleanly.
4. Call `save` (or pass `save: true` on `batch`) when the human asks to persist dirty GUI edits to disk.

**Done when:** `batch` succeeds (`ok: true`) with the new `revision` and all stage **Components**, **Units**, **Pins**, and **Nets** are present in one undoable step.

## 4. Source Components by Assembly Bucket

Every **Component** carries one of four **Assembly Buckets** (`basic_smd`, `extended_smd`, `manual_tht`, `dnp`):

- **SMD (`basic_smd`, `extended_smd`)**:
  1. Call `parts_search` (prefer `basic_only: true` when a JLCPCB Basic SMD part fits) to select an in-stock part with matching value, package/footprint, and LCSC number.
  2. Call `parts_datasheet` with the chosen `lcsc_id` to cache the PDF locally at `datasheets/<lcsc_id>.pdf`.
  3. Persist `footprint` and `sourcing` (`lcsc`, `mpn`, `manufacturer`, `vendor`, `vendor_sku`, `product_url`, `datasheet_url`, `datasheet_path`, `notes`) in the `batch` (`add_component` or `update_component`).
- **THT / External Vendors (`manual_tht`)**:
  1. Research through-hole hardware (e.g., jacks, potentiometers, switches from StewMac, Tayda, Thonk, Mouser) in the browser.
  2. Persist the discovered `vendor`, `vendor_sku`, `product_url`, `datasheet_url`, and pinout `notes` via `batch` (`add_component` or `update_component`).
- **DNP (`dnp`)**:
  - Classify intentionally unpopulated **Components** as `dnp` so KiCad 10 `.kicad_sch` export and BOM filtering exclude them deterministically.

**Done when:** Every SMD **Component** has a valid `footprint` and `lcsc` (with cached datasheet when fetched), and every researched THT **Component** has its vendor sourcing and pinout notes recorded in the **Circuit**.

## 5. Steer the Live Viewport While Explaining

Whenever you explain how a functional **Block**, stage, **Component**, or **Net** works — or walk through an **ERC Diagnostic** or **Review Pin**:

1. Call `viewport_focus` with the primary **Block**, **Component**, **Unit**, or **Net** to pan and zoom the live `netloom-gui` camera.
2. Call `viewport_highlight` with the relevant **Components**, **Units**, and/or **Nets** to illuminate them across both the main canvas and corner minimap while dimming unrelated clutter.
3. Explain the signal flow, biasing, or diagnostic clearly while the stage is illuminated.
4. Clear highlights (`viewport_highlight` with `clear: true`) once the walkthrough finishes or before switching focus to an unrelated stage.

If `netloom-gui` is closed, `{ status: "gui_not_running" }` is non-fatal — continue explaining without failing the turn.

**Done when:** The live canvas and minimap frame and illuminate the exact entities being explained (or headless mode is acknowledged cleanly).

## 6. Gate Export on Clean ERC

Before calling `export`:

1. Call `check` to run deterministic **ERC** on the current **Circuit**.
2. Inspect every active **ERC Diagnostic** (floating **Pins**, undriven **Power Rails**, pin electrical type conflicts, missing SMD `lcsc`/footprint, unused multi-unit **Units**).
3. Fix root causes via `batch` — or, only when an exception is genuinely intentional, record a persisted **ERC Waiver** (`add_erc_waiver`) with a clear rationale.
4. Re-run `check` and verify zero unwaived **ERC** errors remain.
5. Call `export` to generate KiCad 10 `.net`, `.kicad_sch`, and 4-column JLCPCB BOM CSV handoff artifacts.

Use `review_pin` (`add`, `reply`, `resolve`) to leave persistent, non-electrical design questions or decisions anchored to a **Circuit** entity without polluting electrical connectivity or exports.

**Done when:** `check` reports 0 unwaived **ERC** errors before `export` is invoked.

## Reference: Canonical Terminology & Tool Surface

Use canonical Netloom domain terms in all prose, **Review Pins**, and **ERC Waiver** rationales:

- **Circuit** (complete layout-free design), **Symbol Definition** (locked catalog spec), **Block** (functional grouping owning **Units**), **Component** (physical item owning **Units**), **Unit** (functional sub-element belonging to at most one **Block**), **Pin** (connected to a **Net**, floating, or **No-Connect**), **Net** / **Power Rail**, **Assembly Bucket**, **Sheet Layout** (2D arrangement kept separate from **Circuit**), **ERC** / **ERC Diagnostic** / **ERC Waiver**, **Review Pin**.

| Tool | Role |
| --- | --- |
| `init` | Initialize a new **Circuit** and symbol lockfile on disk (supports `adopt: true`) |
| `describe`, `query` | Read **Circuit** summary or run read-only SQL on `:memory:` projection |
| `batch`, `save` | Atomic multi-op mutation (with `expected_revision`) and disk persistence |
| `check`, `export` | Deterministic **ERC** verification and KiCad 10 / JLCPCB BOM handoff |
| `parts_search`, `parts_datasheet` | JLCPCB/LCSC SMD search and local PDF datasheet caching |
| `symbol_refresh`, `review_pin` | Lock **Symbol Definitions** and manage anchored **Review Pin** threads |
| `viewport_state`, `viewport_focus`, `viewport_highlight` | Bidirectional live `netloom-gui` inspection and visual steering |
