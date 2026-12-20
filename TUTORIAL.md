# Circuit Diagram to Hardware Module Tutorial

This walkthrough takes you from **a brand-new, empty project folder** and **a circuit diagram** (a schematic image, PDF, or hand-drawn sketch) to a verified, KiCad 10–ready hardware module with a JLCPCB SMD assembly BOM and complete through-hole sourcing — using **Antigravity (AGY)** with the **Netloom plugin**.

## How the Workflow Works

Netloom splits circuit capture into a tight collaborative loop between you and Antigravity:

- **You** provide the circuit diagram, make design and component decisions, arrange the visual **Sheet Layout** in `netloom-gui`, inspect connections, and take the final exported files into KiCad 10 for PCB layout.
- **Antigravity (AGY)** drives the `netloom` MCP server (`netloom mcp`) to lock KiCad **Symbol Definitions**, search JLCPCB/LCSC for SMD parts and cache datasheets, record manually sourced THT hardware, construct the layout-free **Circuit** stage-by-stage in atomic undoable batches, steer your `netloom-gui` camera while explaining stages, run **ERC**, and export KiCad 10 handoff artifacts.

> **Terminology note:** Netloom uses a strict domain vocabulary (**Circuit**, **Block**, **Component**, **Unit**, **Pin**, **Net**, **Power Rail**, **No-Connect**, **Assembly Bucket**, **Sheet Layout**, **ERC**, **ERC Waiver**, **Review Pin**). See [`GLOSSARY.md`](GLOSSARY.md) if any term is unfamiliar.

---

## Prerequisites

Before creating your new project, make sure you have:

1. **`netloom` and `netloom-gui` binaries on your `PATH`.**  
   Verify in a terminal:
   ```bash
   which netloom netloom-gui
   ```
   If either is missing, install them from the Netloom repository:
   ```bash
   cargo install --path crates/netloom-cli
   cargo install --path crates/netloom-gui
   ```
2. **Project-local Netloom Antigravity Plugin (installed in Step 1 via `netloom agents install`).**  
   This writes `.agents/plugins/netloom/` into your hardware project so Antigravity registers the `netloom` stdio MCP server (`netloom mcp`) and loads the `netloom` circuit-capture skill only for that workspace. Re-run `netloom agents install` anytime after upgrading `netloom` to refresh the plugin files.
3. **KiCad 10 installed on macOS** (`/Applications/KiCad/KiCad.app`).  
   Netloom uses KiCad 10's standard `.kicad_sym` libraries (`/Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols`) once when locking **Symbol Definitions** into your project's `.symbols.kicad_sym` lockfile. After symbols are locked, your Netloom project opens, renders, runs **ERC**, and exports 100% offline. KiCad 10 is also used downstream for PCB layout and optional independent `kicad-cli` verification.
4. **Your circuit diagram** (PNG, JPG, PDF, or clear photo of a hand-drawn schematic).

---

## Step 1: Create a Clean Project Folder

Create an empty directory for your new module and drop your reference circuit diagram into it so both you and Antigravity can refer back to it:

```bash
mkdir my-module && cd my-module
git init
netloom agents install
mkdir -p reference
cp /path/to/your-circuit-diagram.png reference/circuit-diagram.png
```

Add a `.gitignore` for transient lockfiles and optional local caches:

```gitignore
# Transient advisory lockfiles created by Netloom
*.circuit.yaml.lock

# Optional: uncomment if you prefer not to commit cached LCSC datasheet PDFs
# datasheets/

# KiCad autosave / backup files
*-backups/
*.kicad_pcb-bak
*.kicad_sch-bak
fp-info-cache
```

Open this `my-module` directory as your workspace in **Antigravity**.

### Naming Your Board & Initializing `<circuit>.circuit.yaml`

The Netloom plugin launches `netloom mcp` targeting `main.circuit.yaml` in the workspace root by default, though every MCP tool also accepts an explicit `circuit` path (for example, `my_module.circuit.yaml`). Using `main.circuit.yaml` is the zero-configuration default; if you prefer a custom name, just tell Antigravity the filename in your first prompt.

Because `netloom-gui` requires `<circuit>.circuit.yaml` to exist before opening (failing fast with zero disk writes if it is missing), you have two ways to start:

- **Option A — Watch live from minute zero (recommended):** Initialize `main.circuit.yaml` and `main.symbols.kicad_sym` from your project root:
  ```bash
  netloom init
  ```
  *(Or pass a custom stem such as `netloom --circuit my_module.circuit.yaml init`. `netloom init` never overwrites an existing `.circuit.yaml`; if pre-existing sibling files like `.symbols.kicad_sym` or `.layout.yaml` are present, pass `--adopt` to preserve them.)*
- **Option B — Start headless, open the GUI later:** Skip `netloom init`. Antigravity's first `batch` call automatically initializes `main.circuit.yaml` and `main.symbols.kicad_sym` on disk, and you can launch `netloom-gui` right after. (Note: `symbol_refresh` alone writes only `main.symbols.kicad_sym`; if you run `symbol_refresh` before `batch` and want to open `netloom-gui` first, run `netloom init --adopt`.)

---

## Step 2: Launch `netloom-gui` for Live Visual Collaboration

If you ran `netloom init` in Option A (or right after Antigravity's first `batch` edit in Option B), launch `netloom-gui` from your project root in a terminal:

```bash
netloom-gui
```

*(Bare `netloom-gui` opens `main.circuit.yaml` by default; pass a filename such as `netloom-gui my_module.circuit.yaml` if you used a custom stem. A newly initialized board opens as an empty canvas ready for live edits.)*

When `netloom-gui` is running for that board:

- Every Netloom MCP call from Antigravity automatically routes over a local macOS `AF_UNIX` IPC socket (`mode: "ipc"`) directly into your open window.
- Every `batch` mutation from Antigravity appears immediately on the canvas and corner minimap as **one atomic `Cmd+Z` undo step**.
- Unsaved edits mark the document **dirty** until you press `Cmd+S` in the GUI or ask Antigravity to `save`.
- If you close `netloom-gui` at any point, Antigravity seamlessly falls back to locked headless disk mode (`mode: "headless"`) with no interruption.

---

## Step 3: Share Your Circuit Diagram and Plan the Blocks

In Antigravity chat, point Antigravity at your circuit diagram (or attach the image) and tell it your high-level module constraints **before** it starts adding components.

Key things to specify upfront:
1. **Board filename** (e.g., `main.circuit.yaml` or `my_module.circuit.yaml`).
2. **Power Rails**: What supply rails the module uses (e.g., Eurorack `+12V` / `-12V` / `GND`, `+9V` guitar pedal, `+5V` / `+3.3V`), and which rails enter passively via a power header (so Netloom marks them `drive: external` and emits `PWR_FLAG` on KiCad export).
3. **Fabrication & Assembly Buckets**:
   - **`basic_smd`** — Prefer JLCPCB Basic SMD parts (e.g., 0603 resistors/capacitors) to avoid extended-part reel fees.
   - **`extended_smd`** — JLCPCB Extended SMD parts for specialty ICs, op-amps, or diodes.
   - **`manual_tht`** — Through-hole / panel-mount hardware you will solder by hand (jacks, potentiometers, switches, LEDs, power headers).
   - **`dnp`** — Optional or unpopulated components to exclude from the BOM and mark `dnp` in KiCad.
4. **Functional Blocks**: How you want the schematic organized (or ask Antigravity to propose the **Blocks** from the diagram).

### Example Starter Prompt

> Look at `reference/circuit-diagram.png`. I want to build this as a Eurorack module in `main.circuit.yaml` (powered by a 10-pin Eurorack header with externally driven `+12V`, `-12V`, and `GND` **Power Rails**).
>
> Before mutating anything:
> 1. Break the circuit diagram down into logical **Blocks** (for example `power_supply`, `input_stage`, `core_stage`, `output_stage`).
> 2. List every **Component** (including multi-unit ICs and how their **Units** map to **Blocks**) and propose its **Assembly Bucket** (`basic_smd` 0603 passives where possible, `extended_smd` for SMD ICs, `manual_tht` for jacks/pots/switches/headers, `dnp` for any optional parts).
> 3. Flag any unclear values, pinouts, or ambiguities in the diagram so we can resolve them first.

Review Antigravity's breakdown and confirm any ambiguous component values or pinouts from your diagram.

---

## Step 4: Lock KiCad Symbol Definitions (`symbol_refresh`)

Before instantiating **Components**, Netloom needs their flattened **Symbol Definitions** locked in `<circuit>.symbols.kicad_sym`. This lockfile stores exact **Unit** counts, **Pin** numbers, **Pin** names, and **Pin** electrical types so your **Circuit** is deterministic and 100% offline-capable.

Ask Antigravity to lock all required symbols:

> Lock all required **Symbol Definitions** for `main.circuit.yaml` using `symbol_refresh` from `/Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols`. If any part (like a specialty jack, switch, or header) isn't in the standard KiCad libraries, either use a project-local `.kicad_sym` file or create an inline custom **Symbol Definition** for it.

What happens:
- Antigravity calls `symbol_refresh`, pulling standard symbols from KiCad 10's library directory (and resolving symbol `extends` inheritance automatically) and/or materializing inline custom symbols.
- `<circuit>.symbols.kicad_sym` is written atomically and your live `netloom-gui` window refreshes its symbol cache.

---

## Step 5: Source Components & Cache Datasheets

Next, have Antigravity source every **Component** according to its **Assembly Bucket** before (or as) each stage is built:

- **SMD parts (`basic_smd`, `extended_smd`):** Antigravity calls `parts_search` (preferring `basic_only: true` for passives and common parts) to find in-stock JLCPCB/LCSC parts with matching value, tolerance/voltage rating, footprint, and LCSC part number, then calls `parts_datasheet` to cache PDFs locally in `datasheets/<lcsc_id>.pdf`.
- **Through-hole / off-board parts (`manual_tht`):** Ask Antigravity to research hardware from your preferred vendors (e.g., Thonk, Tayda, StewMac, Mouser) — or paste the product links/SKUs you already plan to use. Antigravity records `vendor`, `vendor_sku`, `product_url`, `datasheet_url`, and pinout `notes` on each **Component**.
- **Unpopulated parts (`dnp`):** Marked `dnp` so they appear clearly on the schematic but are excluded from the JLCPCB BOM.

### Example Sourcing Prompt

> Source all **Components** for our planned **Blocks**:
> - For `basic_smd` and `extended_smd` parts, use `parts_search` (preferring `basic_only: true` for 0603 resistors and capacitors) and cache the IC/semiconductor datasheets with `parts_datasheet` into `datasheets/`.
> - For `manual_tht` parts (3.5mm jacks, 9mm alpha pots, 2x5 Eurorack power header), use Thonk / Tayda standard footprints and record vendor, SKU, product URL, and pinout notes.
> - Show me the proposed parts table before wiring the first stage.

---

## Step 6: Build the Circuit Stage-by-Stage in Atomic Batches

Build your module **one functional Block at a time** rather than dumping the entire board in one shot. Each stage lands in `netloom-gui` as a single atomic `batch` (and a single `Cmd+Z` undo entry), making it effortless to cross-check against your reference diagram.

### Example Stage-Build Prompt

> Let's build the `power_supply` **Block** in `main.circuit.yaml` in one atomic `batch`:
> - Add the `power_supply` **Block**, instantiate the power header, protection diodes/ferrites, decoupling capacitors, and any IC power **Units** assigned to `power_supply`.
> - Create the `+12V`, `-12V`, and `GND` **Power Rails** (marking the header-fed rails `drive: external`).
> - Connect all **Pins** according to `reference/circuit-diagram.png`, include the sourced footprints and `sourcing` metadata, and mark any intentionally unused **Pins** as **No-Connect**.
> - Focus and highlight the `power_supply` **Block** in `netloom-gui` when done so I can inspect it.

Repeat for each remaining **Block** in your diagram (`input_stage`, `core_stage`, `output_stage`, etc.):

1. Watch the new **Block** appear live in `netloom-gui`.
2. If anything looks wrong, either ask Antigravity to fix it or hit `Cmd+Z` in `netloom-gui` to undo the entire stage cleanly.
3. Press `Cmd+S` in `netloom-gui` (or tell Antigravity to `save`) once a stage looks good.

> **Tip for multi-unit ICs (e.g., `TL074` quad op-amp):** Netloom eagerly creates all **Units** of a **Component** (e.g., Units 1–4 op-amps + Unit 5 power) when the **Component** is instantiated. Assign each **Unit** to its functional **Block** (Unit 5 to `power_supply`, Unit 1 to `input_stage`, etc.), and if a spare op-amp **Unit** is unused, wire it safely (for example, as a unity-gain buffer tied to `GND`) so **ERC** stays clean.

---

## Step 7: Arrange the Sheet Layout, Inspect, and Review Live

Once your stages are captured, use `netloom-gui` and Antigravity together to verify every connection against your circuit diagram.

### Arrange the Sheet Layout Safely

- Drag **Units** (or multi-selected groups) to mirror the left-to-right signal flow of your reference diagram.
- Press `R` to rotate the selected **Unit**.
- Use trackpad pinch-to-zoom (`Cmd+=` / `Cmd+-`), scroll/drag to pan, drag the corner minimap viewport box, or press `Cmd+0` to fit the whole schematic.
- Press `Cmd+S` to persist your layout to `<circuit>.layout.yaml`.

Because **Sheet Layout** (`<circuit>.layout.yaml`) is strictly separate from the electrical **Circuit** (`<circuit>.circuit.yaml`), moving or rotating **Units** can **never** alter electrical connectivity, **ERC**, or BOM output.

### Bidirectional Live Steering (GUI ↔ AGY)

- **Ask about what you clicked (`GUI → AGY`):** Click any **Component**, **Unit**, **Pin**, or **Net** in `netloom-gui` (clicking a **Net** illuminates every connected segment and pin across both the main canvas and minimap). In Antigravity chat, simply ask:
  > *"What is this highlighted component doing, and does its value match `reference/circuit-diagram.png`?"*
  
  Antigravity calls `viewport_state` automatically to read your live selection — no need to type reference designators.
- **Guided walkthrough (`AGY → GUI`):** Ask Antigravity:
  > *"Walk me through the signal path from input jack to output jack and highlight each stage in `netloom-gui` as you explain it."*
  
  Antigravity calls `viewport_focus` and `viewport_highlight` to pan, zoom, and illuminate each stage live on your canvas and minimap.
- **Inspect sourcing & datasheets in the HUD:** Click any **Component** to open the floating Part Details HUD showing its refdes, value, footprint, **Block**, **Assembly Bucket**, connected **Pins**/**Nets**, vendor SKU, clickable product URL, and one-click local datasheet PDF open.
- **Anchor design notes with Review Pins:** Press `Cmd+Shift+R` (or ask Antigravity to call `review_pin`) to attach persistent discussion threads to any **Component**, **Net**, or **Block** (for example, *"Double-check R12 gain ratio on breadboard"*). **Review Pins** are saved in `<circuit>.circuit.yaml` and strictly excluded from KiCad and BOM exports.

### `netloom-gui` Keyboard Shortcuts

Implemented in [`crates/netloom-gui/src/app.rs`](crates/netloom-gui/src/app.rs):

| Shortcut | Action |
| --- | --- |
| `Cmd+K` | Open Command Palette (fuzzy jump to **Component**/**Unit**/**Block**/**Net**, toggle drawers, export, theme) |
| `Cmd+S` | Save dirty **Circuit** and/or **Sheet Layout** to disk |
| `Cmd+Z` / `Cmd+Shift+Z` | Undo / Redo (including live Antigravity `batch` edits) |
| `R` | Rotate selected **Unit** |
| `Cmd+0` / `F` | Fit entire schematic to view |
| `Cmd+=` / `Cmd+-` (or `=` / `+` / `-`) | Zoom in / Zoom out (or trackpad pinch-to-zoom) |
| `Cmd+Shift+E` | Toggle **ERC Diagnostics** drawer |
| `Cmd+Shift+R` | Toggle **Review Pins** drawer |
| `Cmd+Shift+T` | Toggle light / dark theme |
| `Cmd+E` | Export KiCad 10 handoff artifacts into the board's parent directory |
| `Esc` | Dismiss active draft/drawer, or clear selection and highlights |
| `Cmd+Q` | Quit `netloom-gui` |

---

## Step 8: Run ERC and Reach Zero Unwaived Errors

Before exporting, gate your design on a clean Electrical Rules Check (**ERC**). Ask Antigravity:

> Run **ERC** (`check`) on `main.circuit.yaml`. For every **ERC Diagnostic**, focus the viewport on the affected entity, explain the root cause, and let's fix all real issues (or record an explicit **ERC Waiver** only where intentional).

Netloom's deterministic **ERC** checks for:
- Floating **Pins** (unconnected pins not explicitly marked **No-Connect**)
- Undriven **Power Rails** (missing power output or `drive: external` flag)
- **Pin** electrical type conflicts (e.g., two outputs driving the same **Net**)
- Missing `lcsc` part numbers or `footprint`s on `basic_smd` / `extended_smd` **Components**
- Unused **Units** on multi-unit ICs

You can also open the **ERC** drawer directly in `netloom-gui` with `Cmd+Shift+E` and click any diagnostic to jump straight to it on the canvas. Re-run `check` until **0 unwaived ERC errors** remain, then save (`Cmd+S` or `save`).

---

## Step 9: Export KiCad 10 Handoff Artifacts & Finish in KiCad

Once **ERC** is clean, ask Antigravity to export into a dedicated `kicad/` subdirectory (note: pressing `Cmd+E` directly in `netloom-gui` exports to the board's parent directory rather than `kicad/`, per [`crates/netloom-gui/src/app.rs`](crates/netloom-gui/src/app.rs) and [`crates/netloom-gui/src/session.rs`](crates/netloom-gui/src/session.rs)):

> Export KiCad 10 handoff artifacts (`export`) for `main.circuit.yaml` into `kicad/`.

Netloom writes three deterministic handoff files into `kicad/` (or the board's parent directory when triggered via `Cmd+E`, for board stem `main`):

| Artifact | Description |
| --- | --- |
| `kicad/main.net` | Deterministic KiCad 10 netlist (version E) with complete pin/net connectivity and fabrication attributes. |
| `kicad/main.kicad_sch` | Self-contained KiCad 10 schematic with embedded flattened `lib_symbols`, honoring your `main.layout.yaml` placements (or deterministic auto-layout fallback), isolated `PWR_FLAG` symbols, `no_connect` markers, and `dnp` / `exclude_from_bom` flags. |
| `kicad/main_jlcpcb_bom.csv` | 4-column JLCPCB PCBA BOM (`Comment,Designator,Footprint,LCSC Part #`) containing `basic_smd` and `extended_smd` **Components** only (grouped, ready for JLCPCB upload; `manual_tht` and `dnp` excluded). |

### Optional: Independent KiCad 10 CLI Verification

If KiCad 10 is installed, you can independently verify the exported schematic from the terminal:

```bash
/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli sch erc kicad/main.kicad_sch
/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli sch export netlist kicad/main.kicad_sch -o kicad/kicad_check.net
```

### Continuing to PCB Layout & Manufacturing

1. Open `kicad/main.kicad_sch` in **KiCad 10** to inspect the schematic.
2. Open the **PCB Editor** (`main.kicad_pcb`), run **Tools → Update PCB from Schematic** (`F8`), define your board outline (for example, Eurorack PCB dimensions and mounting holes), place footprints, route copper traces, add silkscreen, and run DRC.
3. Export Gerbers, drill files, and the CPL (Pick & Place) file from KiCad 10, and upload them alongside `kicad/main_jlcpcb_bom.csv` to JLCPCB for SMD assembly.
4. Order your `manual_tht` parts using the vendor SKUs and links stored in `main.circuit.yaml` (you can ask Antigravity to run a `query` SQL report over `components` + `sourcing` to print a clean THT shopping list!).

---

## Final Project Layout

When you finish, your clean project directory looks like this:

```text
my-module/
├── .agents/
│   └── plugins/
│       └── netloom/            # Project-local Antigravity plugin (`netloom agents install`)
├── .gitignore
├── main.circuit.yaml          # Source of truth (commit to Git)
├── main.symbols.kicad_sym     # Flattened KiCad 10 symbol lockfile (commit to Git)
├── main.layout.yaml           # 2D Sheet Layout sidecar (commit or regenerate anytime)
├── reference/
│   └── circuit-diagram.png     # Original circuit diagram
├── datasheets/
│   └── C6972.pdf               # Cached LCSC datasheets
└── kicad/
    ├── main.net                # KiCad 10 netlist (version E)
    ├── main.kicad_sch          # Flattened KiCad 10 schematic
    └── main_jlcpcb_bom.csv     # 4-column JLCPCB SMD assembly BOM
```

---

## Troubleshooting

- **`netloom-gui` fails to open with "circuit file not found":** `netloom-gui` requires `<circuit>.circuit.yaml` to exist first and exits without writing any files. Run `netloom init` (or `netloom --circuit <path> init` for a custom board path), or let Antigravity run its first `batch` headless and then launch `netloom-gui`.
- **Antigravity edits aren't appearing live in `netloom-gui`:** Make sure both `netloom-gui` and Antigravity are targeting the exact same board path (`main.circuit.yaml` by default). If `netloom-gui` has a different board file open, `netloom mcp` safely falls back to headless disk mode (`mode: "headless"`).
- **A `batch` call returns `CONFLICT`:** Normal optimistic-concurrency protection when the board revision changed. Antigravity will re-read `describe` to get the latest `revision` and retry cleanly.
- **A symbol from the diagram isn't in KiCad's standard libraries:** Ask Antigravity to pass a project-local `.kicad_sym` file (`local_sym_files`) or an inline custom pin specification (`custom_symbols`) to `symbol_refresh`.
