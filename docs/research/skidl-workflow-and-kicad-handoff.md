# SKiDL Circuit-Capture Workflows & KiCad 10 Handoff Contracts

> **Historical research note:** Pre-implementation research carried over from `gpui-kit-exploration`. See [`docs/spec.md`](../spec.md) and [`docs/adr/`](../adr/) for the implemented Netloom architecture.

**Ticket:** Wayfinder Research #4 (`domesticmouse/gpui-kit-exploration`)  
**Primary Sources Audited:**
- `domesticmouse/EnvelopeFollowerWithSkewLimiter` (`envelope_follower.py`, `envelope_follower.net`, `envelope_follower.kicad_sch`, `jlcpcb_bom.csv`)
- `domesticmouse/konstruct-8-modules` (`shared/circuits/{parts,blocks,export,output_mixer_2}.py`, `modules/*/kicad/*.net`, `docs/research/skidl-kicad10-schematics.md`)
- `domesticmouse/Bravo` (`M6-Rebuild/bravo_m6.py`, `M7-Rebuild/bravo_m7.py`, `M{6,7}-Rebuild/bravo_m{6,7}.net`)
- `domesticmouse/py32-drum-sequencer` (`hardware/k8_seq.py`, `hardware/k8_seq.net`, `docs/tutorial/04-bom-skidl-and-schematic.md`)
- Local hardware skills in this repo (`.agents/skills/skidl/`, `.agents/skills/kicad-schematic-layout/`, `.agents/skills/describe-schematic-pdf/`)
- Local KiCad `10.0.1` installation (`/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli` and `/Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols/{Device,Amplifier_Operational}.kicad_sym`)

---

## 1. Real Circuit-Capture Patterns & SKiDL Friction Points

### 1.1 Portfolio Scale Across the Four Reference Repositories

Every complete board in the four reference repositories sits between **80 and 304 components** (excluding the 6-part passive mechanical riser in `konstruct-8-modules`):

| Repository / Board | Domain | Components | Nets | DNP Parts | Key ICs |
| :--- | :--- | ---: | ---: | ---: | :--- |
| `EnvelopeFollowerWithSkewLimiter` | 6 HP Eurorack analog | 80 | 48 | 12 | `2× TL074HIDR` (`U1`, `U2`) |
| `konstruct-8/kick-drum` | Eurorack analog drum voice | 96 | 52 | 9 | `TL074H` (`U1`) + discrete BJTs |
| `konstruct-8/output-mixer-2` | Eurorack mixer + HP amp | 89 | 52 | 8 | `2× TL074H` (`U1`, `U2`), `OPA1688` (`U3`) |
| `konstruct-8/snare-drum` | Eurorack analog drum voice | 115 | 64 | 11 | `2× TL074H` (`U1`, `U2`) |
| `konstruct-8/hi-hat` | Eurorack analog + CMOS noise | 123 | 70 | 10 | `CD40106` (`DD1`), `TL074H` (`U1`) |
| `konstruct-8/fm-drum` | Eurorack FM voice | 160 | 93 | 15 | `2× TL074H` (`U1`, `U2`) |
| `konstruct-8/drum-seq-riser` | Passive MX switch riser | 6 | 11 | 0 | None (connectors/switches only) |
| `Bravo/M6-Rebuild` | 8-bit CPU LED display board | 157 | 193 | 0 | `8× SN74AHCT541PWR` (`U1`–`U8`) |
| `Bravo/M7-Rebuild` | PY32 MCU + USB hub + I/O exp | 103 | 125 | 7 | `PY32F071` QFN-64, `SL2.1A`, `CH340N`, `2× TPS2116`, `2× MCP23S17` |
| `py32-drum-sequencer` (`K8-SEQ`) | 34 HP Eurorack MCU sequencer | 304 | 239 | 19 | `PY32F040C1BT6`, `TPS54302`, `ME6211`, `CH340X`, `3× TLC5916`, `4× 74HC165D`, `TL074H` |

*Source: direct inspection of each board's committed `.net` file via GitHub API.*

---

### 1.2 Recurring Circuit-Capture Constructs

1. **Hierarchical Functional Blocks (`@subcircuit`) & Parameterized Reuse**
   - Every analog and mixed-signal board is decomposed into `@subcircuit` blocks of roughly 4–20 parts: e.g., `power_supply`, `input_preamp`, `precision_fwr`, `slew_input_and_limiter`, `smooth_filter`, `output_summer_and_offset`, `led_driver` (`envelope_follower.py`).
   - `konstruct-8-modules/shared/circuits/blocks.py` and `output_mixer_2.py` elevate `@subcircuit` blocks into reusable multi-board modules (`standalone` vs. `combined-unit`) by injecting `ref_prefix`, `net_prefix`, `refs: dict[str, str]`, `test_points: dict[str, str | None]`, and `pot_factory` hooks.
   - Explicit `tag="..."` strings are passed to every `Part(...)` and `@subcircuit(...)` invocation so KiCad UUID `tstamps` remain deterministic across regenerations (`.agents/skills/skidl/references/advanced_patterns.md`).

2. **Multi-Unit ICs & Custom MCU Symbols**
   - Analog boards pass shared multi-unit IC objects (`u1`, `u2` of `Amplifier_Operational:TL074`) across multiple `@subcircuit` boundaries—e.g. `U1` pins `4, 11` wired in `power_supply`, `U1[1..3]` in `input_preamp`, `U1[5..10]` in `precision_fwr`, and `U1[12..14]` in `slew_input_and_limiter` (`envelope_follower.py`).
   - Digital boards handle missing stock MCU symbols in two ways:
     - **Ad-hoc `SkidlPart` in Python** (`Bravo/M7-Rebuild/bravo_m7.py`: `make_py32f071_u1()` builds a 65-pin `PY32F071R1xU6` QFN-64+EP using `SchLib(tool=SKIDL)` + `SkidlPart` + 65 `Pin(num, name, pin_types.*)` definitions).
     - **Project-local `.kicad_sym` library** (`py32-drum-sequencer/hardware/K8_SEQ.kicad_sym` registered via `lib_search_paths[KICAD].append(...)`, defining `PY32F040C1BT6` and `CH340X_3V3` with pin 10 `V3` set to `power_in`).

3. **Power Rails, Protection, Polarity & Decoupling**
   - **Eurorack `±12V`:** Shrouded 2×5 IDC header (`Connector_Generic:Conn_02x05_Odd_Even`, pins `1,2=-12V`, `3..8=GND`, `9,10=+12V`) → series Schottky diodes (`B5819W`, `SOD-123`) → `10R` RC filter/sacrificial resistors → `47uF 35V` bulk electrolytics (**note inverted negative-rail polarity:** `C2[1] (+)` ties to `GND`, `C2[2] (-)` ties to `-12V`) + `100nF` 0603 local decoupling per IC rail. `output_mixer_2.py` splits post-Schottky rails into `±12V_MIX` and `±12V_HP`.
   - **USB-C / MCU `5V` & `3.3V`:** `Bravo/M7` uses dual `TPS2116DRLR` ideal-diode power muxes + `LDL1117S50R` + `MIC5504-3.3YM5` + `CJ431` shunt clamp + ferrite bead `VCCA`; `K8-SEQ` uses `TPS54302` buck (`+12V → +5V`) + `ME6211` LDO (`+5V → +3.3V`) + USB-C ESD (`USBLC6-2SC6`).
   - Power nets are tagged with `NetClass` (e.g. `Power`, `HighCurrentPower`) and marked `net.drive = POWER` to satisfy SKiDL's ERC on passive connectors.

4. **Mixed-Assembly BOM Metadata & 4-Bucket Component Classification**
   - Every repo uses a central catalog dict (`RESISTOR_SPECS`, `R_0603_CATALOG` `NamedTuple`, or `_smd_res_tpl()` template factories) attaching structured metadata via `part.fields`:
     - `LCSC`, `MPN`, `Manufacturer`, `JLCPCB_Class` (`"Basic"`, `"Extended"`, `"Manual THT"`, `"DNP THT"`), `Silkscreen` (consumed directly by `kicad-pcbnew-layout` and `kicad-silkscreen-markup`), `Notes` (alternate SKUs/packages, tolerance, dielectric), and `Tayda` / `Tayda_SKU`.
   - Components split cleanly into **4 buckets**:
     1. **JLCPCB Basic SMD** (`$0` feeder fee — all standard 0603/0805 passives, `B5819W`, `1N4148W`)
     2. **JLCPCB Extended SMD** (`~$3` feeder fee — tightly minimized: e.g. only 3 Extended SKUs in `EnvelopeFollower`: `TL074HIDR`, `BAT54S`, `10k 0.1%`)
     3. **Manual THT / Panel** (Thonkiconn `WQP-PJ398SM` jacks, Alpha 9mm pots, WIMA box film caps, toggle/tact switches, 3mm/bipolar LEDs, 2×5 IDC headers — `exclude_from_pos_files = True`, routed to Tayda BOM & InteractiveHtmlBom `Manual THT` whitelist)
     4. **DNP / Optional** (bring-up test points `TP1`–`TP12`, optional barrel jack `J4` — `part.dnp = True`, `part.exclude_from_bom = True`, `part.exclude_from_pos_files = True`)

5. **ERC Overrides & Domain `erc_assert()` Invariants**
   - Passive power entry requires `vp.drive = POWER`, `vm.drive = POWER`, `gnd.drive = POWER`.
   - Intentionally unused pins (output jack `TN` switched contacts, unused MCU/bus header pins) are explicitly tied to `builtins.NC`.
   - Mature scripts encode high-value electrical assertions evaluated during `ERC()`:
     - Exact net-set equality against the design spec (`envelope_follower.py`: `len == 48` nets)
     - Polarity checks (`_part('C2')[1].net.name == 'GND' and _part('C2')[2].net.name == '-12V'`)
     - Asymmetrical SOT-23 pinout checks (`D3` `BAT54S` pins `1, 2, 3`)
     - DNP flag enforcement across all `TP*` parts
     - Hardware strap & capacitance budget checks (`bravo_m7.py`: `MCP23S17` A0–A2 address straps, USB-side total capacitance `< 10.0 uF` inrush limit, LDO output capacitance in `[1.0, 22.0] uF`).

---

### 1.3 Concrete SKiDL Friction Points (Primary-Source Evidence)

Across the four repos and `.agents/skills/skidl/`, the same structural pain points recur:

1. **Dual-Script Split & Zero Live Visual Feedback:** SKiDL's built-in `generate_schematic()` (`schematizer==0.2.0`) cannot produce publication-grade schematics—default `auto_stub=False, retries=2` throws `RoutingFailure`, `flatness > 0` with `@subcircuit` silently deletes wires and disconnects decoupling cap pins (`unconnected-(C1-Pad1)`), and negative rails (`-12V`, `-5V`) miss `_POWER_NET_RE` (`konstruct-8-modules/docs/research/skidl-kicad10-schematics.md`). Consequently, **every repo ended up maintaining a second 40–64 KB Python script** (`generate_schematic.py` / `schematic.py` / `bravo_m7_sch.py` using `SchematicBuilder`) purely to hand-place symbols and route wires on an A3 sheet, followed by PDF export + PNG crop inspection.
2. **Silent Metadata Traps in Python API:**
   - `SkidlBaseObject.__setattr__` ignores new keys not already in `part.fields`, so `Part(..., LCSC="C14663")` or `part.LCSC = "..."` silently drops the field from `.net` and `.xml` exports (`.agents/skills/skidl/references/jlcpcb_bom.md`).
   - `Part.__call__` expects singular `value=[...]`; passing `values=[...]` is silently ignored in `skidl==3.0.0`, leaving `"R"`/`"C"` on every part.
   - `NC` and `default_circuit` are injected into Python's `builtins` rather than `skidl.__all__` (`from skidl import NC` raises `ImportError`).
3. **`PWR_FLAG` Lifecycle Split:** Setting `net.drive = POWER` satisfies SKiDL `ERC()` but does not emit KiCad `power:PWR_FLAG` symbols, causing KiCad 10 Eeschema ERC to fail with `[power_pin_not_driven]`. Conversely, adding `Part("power", "PWR_FLAG")` before `generate_netlist()` crashes with `ERROR: No footprint for PWR_FLAG/#FLG*` or leaks `#FLG*` into BOMs (`konstruct-8-modules/shared/circuits/export.py`).
4. **Broken `generate_xml()` in SKiDL 3.0.0:** `skidl==3.0.0`'s `generate_xml()` emits malformed XML (`part=""...""` and raw S-expressions inside `<fields>`), forcing `envelope_follower.py` to write a custom `ElementTree` exporter (`generate_kicad_xml()`).
5. **Environment & Sandbox Fragility:** Importing `skidl` immediately touches `~/Library/Application Support/skidl` and `~/.matplotlib`, requires 5 versioned `KICAD*_SYMBOL_DIR` env vars before import, writes `<script>.log`/`.erc`/`*_sklib.py` into `os.getcwd()`, and silently falls back to `(libsource (lib "NO_LIB") ...)` if macOS sandboxing blocks reads under `/Applications/KiCad/...` (`.agents/skills/skidl/SKILL.md`).
6. **Non-Interactive Pin Discovery & Ref/Net Boilerplate:** Authors must run ad-hoc `python -c 'print(show(...))'` lookups to discover pin numbers/names (and avoid traps like `Device:Q_NPN_BEC` not existing in KiCad 10), and manually thread `ref_prefix`/`net_prefix`/`resolve_ref()` helpers through reusable blocks.

---

## 2. KiCad 10 Handoff Contracts

Any replacement circuit-capture tool must emit outputs that pass KiCad `10.0.1` (`kicad-cli`) and downstream PCB/PCBA tooling with **zero errors and 100% netlist/DNP parity**.

### 2.1 KiCad S-Expression Netlist (`.net`)

Verified by comparing SKiDL `3.0.0`'s `envelope_follower.net` against `kicad-cli 10.0.1 sch export netlist --format kicadsexpr`:

| Feature | SKiDL 3.0.0 `.net` (`version "D"`) | KiCad 10 Eeschema `.net` (`version "E"`) | Downstream Contract Requirement |
| :--- | :--- | :--- | :--- |
| Root wrapper | `(export (version "D") (design ...) (components ...) (nets ...))` | `(export (version "E") (design ...) (components ...) (libparts ...) (libraries) (nets ...))` | Both `D` and `E` are accepted by `pcbnew` and `inspect_schematic_inputs.py`; emitting **`version "E"` with `(libparts ...)` and `(libraries)`** matches native KiCad 10. |
| `(design ...)` | `(source ...)`, `(date ...)`, `(tool ...)`, `(sheet (number N) (name "/sub/") (tstamps "/uuid/"))` | Same, with `(sheet (number "1") (name "/") (tstamps "/"))` | Root hierarchy sheet must be `"/"` (never non-empty). |
| `(components ...)` | `(comp (ref "C1") (value "47uF 35V") (footprint "Lib:FP") (fields (field (name "LCSC") "...") ...) (libsource (lib "Device") (part "C_Polarized")) (sheetpath (names "...") (tstamps "...")) (component_classes) (tstamps "uuid"))` | Adds `(property (name "...") (value "..."))` mirror for each field + `(property (name "dnp"))` / `(property (name "exclude_from_bom"))` when set | Every physical component must have a `"Lib:Footprint"` string, valid `(libsource (lib "...") (part "..."))` (**never `"NO_LIB"`**), deterministic UUID `(tstamps ...)`, custom `(fields ...)` (`LCSC`, `MPN`, `Manufacturer`, `JLCPCB_Class`, `Silkscreen`, `Notes`), and `(property (name "dnp"))` / `(property (name "exclude_from_bom"))` for DNP parts. **Zero `#PWR*` or `#FLG*` virtual symbols.** |
| `(libparts ...)` & `(libraries ...)` | Omitted by SKiDL 3.0.0 | `(libparts (libpart (lib "...") (part "...") (description "...") (docs "...") (footprints (fp "...")) (fields ...) (pins (pin (num "1") (name "...") (type "output")) ...)))` and `(libraries)` | Including `(libparts ...)` makes the `.net` self-describing for KiCad 10 and external analyzers. |
| `(nets ...)` | `(net (code 1) (name "+12V") (class "Power,Default") (node (ref "U1") (pin "4") (pintype "POWER-IN")) ...)` | `(net (code "1") (name "+12V") (class "Default") (node (ref "U1") (pin "4") (pinfunction "V+_4") (pintype "power_in")) ...)` | Every connected pin appears in exactly one `(net ...)` with matching `ref` and `pin` number (even for symmetric 2-pin `R`/`C` parts, pin `1` vs `2` must match `.kicad_sch`). Unconnected/NC pins are omitted or placed in `unconnected-*` nets ignored by parity diff. |

---

### 2.2 KiCad 10 Schematic S-Expression (`.kicad_sch`)

Verified against `kicad-cli 10.0.1`, `envelope_follower.kicad_sch`, and `.agents/skills/kicad-schematic-layout/references/kicad10_sch_mechanics.md`:

1. **Header & Sheet Wrapper:**
   ```lisp
   (kicad_sch
     (version 20251024)
     (generator "eeschema")
     (generator_version "10.0")
     (uuid "<root-uuid>")
     (paper "A3")
     (title_block ...)
     (lib_symbols ...)
     ...
     (sheet_instances (path "/" (page "1")))
     (embedded_fonts no)
   )
   ```
   *(Note: `20250114` from KiCad 9 is also readable by KiCad 10, but `20251024` is native KiCad 10 and eliminates version-upgrade diffs.)*

2. **Embedded `(lib_symbols ...)` Flattening Invariant:**
   - Every placed symbol's `lib_id` (`"Lib:Sym"`) must be embedded in `(lib_symbols ...)`.
   - **Must flatten `(extends "Parent")` inheritance:** KiCad 10 rejects or flags `lib_symbol_mismatch` on unflattened `(extends ...)` inside `(lib_symbols ...)`. Recursively merge parent header flags (`pin_names`, `in_bom`, `on_board`, `in_pos_files`, `duplicate_pin_numbers_are_jumpers`), override child `(property ...)` blocks, copy parent `(symbol "<Parent>_u_s" ...)` sub-symbols renamed to `"<Child>_u_s"`, drop `(extends ...)`, and rename the top-level symbol to `"<Lib>:<Sym>"`. This yields **0 `lib_symbol_mismatch` warnings** in KiCad 10 ERC.

3. **Placed `(symbol ...)` Instances:**
   - Must include `(lib_id "Lib:Sym")`, `(at x y angle)` (and optional `(mirror x)` or `(mirror y)` — **never combine `angle != 0` with `mirror`**), `(unit N)` (`1..5` for `TL074`), `(exclude_from_sim no)`, `(in_bom yes|no)`, `(on_board yes)`, `(dnp yes|no)`, `(uuid "...")`.
   - Must include `(pin "<num>" (uuid "..."))` for every pin belonging to that unit.
   - Must include `(instances (project "<project_name>" (path "/<root_uuid>" (reference "<ref>") (unit <N>))))`. Use `""` for `<project_name>` on standalone `.kicad_sch` files (or the `.kicad_pro` stem when inside a KiCad project) to avoid `schematic has annotation errors` during `kicad-cli sch export netlist`.
   - Multi-unit ICs share the same `Reference` (`"U1"`) across `(unit 1)`..`(unit 5)`.

4. **Connectivity Primitives (`wire`, `junction`, `label`, `global_label`, `power`, `no_connect`):**
   - `(wire (pts (xy x1 y1) (xy x2 y2)) (stroke (width 0) (type default)) (uuid "..."))` — coordinates on the `1.27 mm` (`2.54 mm` preferred) grid.
   - `(junction (at x y) (diameter 0) (color 0 0 0 0) (uuid "..."))` — emit **only** where `wire_endpoints + pin_count >= 3` or a wire endpoint/pin lands strictly inside another wire segment (never on 2-wire corners or non-connecting crossings).
   - `(label "NET_NAME" (at x y angle) (fields_autoplaced yes) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid "..."))` — anchor directly on open stub wire endpoints to prevent `unconnected_wire_endpoint`. Use `(global_label ...)` for multi-sheet nets.
   - **Never emit `(justify center)`** — KiCad 10 rejects `(justify center)` as a syntax error (`rc=3`); omit horizontal justify to center.
   - `(no_connect (at x y) (uuid "..."))` — required on every intentionally unconnected pin (`AudioJack2_SwitchT.TN`, unused switch throws, unused MCU pins) to prevent `pin_not_connected`.
   - **Power symbols & `PWR_FLAG`:** `power:+12V` (`angle=0`), `power:-12V` (`angle=180` so arrow hangs down), `power:GND` (`angle=0`), and `power:PWR_FLAG` (`Reference "#FLG001"`, `in_bom no`, `exclude_from_sim yes`) placed once per passive-driven rail (`+12V`, `-12V`, `GND`) on a short tap **only in `.kicad_sch`** (never in `.net` or BOMs).

5. **Hard Verification Gate (`kicad-cli 10.0.1`):**
   - `kicad-cli sch erc --severity-all --format json <file.kicad_sch>`: **0 errors**, **0 warnings** (`0` `unconnected_wire_endpoint`, `0` `label_dangling`, `0` `pin_not_connected`, `0` `power_pin_not_driven`, `0` `multiple_net_names`, `0` `lib_symbol_mismatch`). Note: in sandboxed runs where global `sym-lib-table` is unreadable, `lib_symbol_issues` notices mask `lib_symbol_mismatch`, so final ERC must run with global tables accessible.
   - `kicad-cli sch export netlist --format kicadsexpr <file.kicad_sch>`: **100% component parity** (`value`, `footprint`, `dnp`, `exclude_from_bom`) and **100% pin-group net parity** against `.net` (ignoring `#PWR*`/`#FLG*` and `unconnected-*`), with **0 `PWR_FLAG` occurrences** in `.net` and BOM CSVs.

---

### 2.3 JLCPCB PCBA BOM CSV

Verified against `EnvelopeFollowerWithSkewLimiter/jlcpcb_bom.csv`, `konstruct-8-modules/shared/circuits/export.py`, `py32-drum-sequencer/hardware/k8_seq.py`, and `.agents/skills/skidl/references/jlcpcb_bom.md`:

- **Exact 4-column header:**
  ```csv
  Comment,Designator,Footprint,LCSC Part #
  ```
- **Grouping & formatting rules:**
  - Group key: `(value_str, footprint_name_without_lib_prefix, lcsc_part_number)` — e.g. `Capacitor_SMD:C_0603_1608Metric` → `C_0603_1608Metric`.
  - `Designator`: comma-space-separated list sorted naturally (`R1, R2, R10`, never `R1, R10, R2`), RFC 4180 quoted when multiple refs are present (`"C3, C4, C5, C6"`).
  - Line endings: `\n` (UTF-8, no BOM).
- **Exclusion rules (default `include_tht=False`):**
  - Exclude any part where `LCSC` is empty/missing.
  - Exclude any part where `dnp == True` OR `exclude_from_bom == True`.
  - Exclude any part where `"THT"` appears in `JLCPCB_Class` (e.g. `"Manual THT"`, `"DNP THT"`).
  - Never emit virtual symbols (`#PWR*`, `#FLG*`, fiducials, mounting holes).
- **Hybrid hand-assembly companion outputs:** `py32-drum-sequencer` also exports a 6-column `tayda_tht_bom.csv` (`Tayda SKU,Qty,Comment,MPN,Designator,Footprint`) filtered on non-DNP parts with `Tayda_SKU`, and `konstruct-8-modules` configures InteractiveHtmlBom with board variant field `JLCPCB_Class` whitelisted to `Manual THT`.

---

### 2.4 Local KiCad 10 `.kicad_sym` Library Parsing Requirements

Verified directly against `/Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols/Device.kicad_sym` (`R`) and `Amplifier_Operational.kicad_sym` (`TL074` + `LM2902`):

1. **File envelope:** `(kicad_symbol_lib (version 20251024) (generator "kicad_symbol_editor") (generator_version "10.0") (symbol "<Name>" ...) ...)`
2. **Symbol inheritance (`extends`):**
   - `TL074` contains **no geometry and no pins**—only `(extends "LM2902")`, overridden `(property ...)` entries (`Value`, `Datasheet`, `Description`, `ki_keywords`, `ki_fp_filters`), and `(embedded_fonts no)`.
   - A `.kicad_sym` parser **must** resolve `(extends "<Parent>")` recursively within the same library file, inheriting parent flags (`pin_numbers`, `pin_names`, `exclude_from_sim`, `in_bom`, `on_board`, `in_pos_files`, `duplicate_pin_numbers_are_jumpers`) and all parent sub-symbols (`<Parent>_<unit>_<style>`), while overriding any `(property "<Key>" ...)` redefined by the child.
3. **Multi-unit sub-symbol naming (`<SymName>_<unit>_<style>`):**
   - `<unit> == 0`: shared body graphics common to all units (e.g. `R_0_1` rectangle).
   - `<unit> >= 1`: unit-specific graphics and pins (e.g. `LM2902_1_1`..`LM2902_4_1` are the four op-amp triangles; `LM2902_5_1` is the power unit with `4=V+`, `11=V-`).
   - `<style>`: `0` = common across body styles, `1` = standard/normal body style, `2` = DeMorgan alternate (parsers extracting standard pinouts filter `style in (0, 1)`).
4. **Pin S-expression structure & coordinate system:**
   ```lisp
   (pin power_in line
     (at -2.54 7.62 270)
     (length 3.81)
     (name "V+" (effects (font (size 1.27 1.27))))
     (number "4" (effects (font (size 1.27 1.27))))
   )
   ```
   - **Electrical types:** `input`, `output`, `bidirectional`, `tri_state`, `passive`, `free`, `unspecified`, `power_in`, `power_out`, `open_collector`, `open_emitter`, `no_connect`.
   - **Pin coordinates `(at x y angle)`:** Local **Y-up** coordinates in mm; `(x, y)` is the wire connection endpoint, and `angle` (`0`, `90`, `180`, `270`) points from the endpoint **into** the symbol body by `length`. Converting to schematic sheet coordinates (Y-down) flips Y: `wy = sy - ry` (see transform table in `.agents/skills/kicad-schematic-layout/references/kicad10_sch_mechanics.md`).
   - **Pin names may be empty (`""`)** (e.g. `R` pins `1`, `2` and `LM2902` outputs `1`, `7`, `8`, `14`), so parsers must always key pins by `(unit, number)` rather than `name`.

---

## 3. Shared Benchmark Circuit Recommendation

### Recommendation: **Envelope Follower U1 Front-End Slice** (35 Components)

**Source:** Cleanly bounded single-IC slice of `domesticmouse/EnvelopeFollowerWithSkewLimiter/envelope_follower.py` (`power_supply` [U1 slice] + `U1` `TL074HIDR` + `input_preamp` + `precision_fwr` + `U1D` unity-gain output buffer + `rect_output` + `test_points` `TP1`–`TP5`).

#### Summary Metrics
- **Total Components:** **35** (target range: 20–45)
  - **23 JLCPCB SMT PCBA placements** across **9 unique LCSC lines** (6 Basic, 3 Extended: `TL074HIDR` `C2878713`, `BAT54S` `C83935`, `10k 0.1%` `C95204`)
  - **7 Manual THT / panel parts** (`J_PWR`, `C1`, `C2`, `J1`, `RV1`, `C7`, `J2`)
  - **5 DNP THT test points** (`TP1`–`TP5`, `dnp=True`, `exclude_from_bom=True`, `exclude_from_pos_files=True`, LCSC `C5199801`)
- **Active Nets:** **21** (`+12V`, `-12V`, `GND`, 4 power-protection nets, 6 preamp nets, 6 FWR nets, 2 output nets) + **1 explicit `NC` pin** (`J2.TN`)
- **Multi-Unit IC:** `U1` (`Amplifier_Operational:TL074`, `(extends "LM2902")`) with **5 / 5 units utilized**:
  - `U1A` (`1, 2, 3`): AC-coupled ×2.00 input preamp
  - `U1B` (`5, 6, 7`): Precision half-wave rectifier (with `D3` `BAT54S`)
  - `U1C` (`8, 9, 10`): Precision full-wave summing amplifier
  - `U1D` (`12, 13, 14`): Unity-gain output buffer (eliminates floating op-amp unit ERC errors and drives `R15` → `J2`)
  - `U1E` (`4, 11`): Split `±12V` power unit with local decoupling (`C3`, `C4`)
- **Custom `.kicad_sym` Required:** **0** — every symbol exists in stock KiCad `10.0.1` libraries.

#### Block & Component Manifest

| Block | Qty | Components | KiCad 10 Symbols | Assembly Bucket |
| :--- | ---: | :--- | :--- | :--- |
| Top-level IC | 1 | `U1` (`TL074HIDR`) | `Amplifier_Operational:TL074` (5 units, `extends LM2902`) | Extended SMD (`C2878713`) |
| `power_supply` | 9 | `J_PWR`, `D1`, `D2`, `R1`, `R2`, `C1`, `C2`, `C3`, `C4` | `Conn_02x05_Odd_Even`, `D_Schottky`, `R`, `C_Polarized`, `C` | 6 Basic SMD + 3 Manual THT |
| `input_preamp` | 10 | `J1`, `RV1`, `C7`, `C8`, `C9`, `R3`, `R4`, `R5`, `R6`, `R7` | `AudioJack2_SwitchT`, `R_Potentiometer`, `C`, `R` | 4 Basic SMD + 3 Extended SMD + 3 Manual THT |
| `precision_fwr` | 8 | `D3`, `R8`–`R14` | `Diode:BAT54S`, `Device:R` | 8 Extended SMD (`C83935`, `C95204`) |
| `rect_output` | 2 | `R15` (`1k`), `J2` (`RECT OUT`) | `Device:R`, `AudioJack2_SwitchT` (`TN=NC`) | 1 Basic SMD + 1 Manual THT |
| `test_points` | 5 | `TP1` (`GND`), `TP2` (`+12V`), `TP3` (`-12V`), `TP4` (`PRE`), `TP5` (`RECT`) | `Connector:TestPoint` | 5 DNP THT (`C5199801`) |

#### Why This Slice Is the Best Benchmark Across All Four Repos

1. **Right-sized without losing realism:** Every complete board across all four repos is 80–304 parts (too large for fast throwaway prototypes), while `drum-seq-riser` (6 parts) has no ICs, no power rails, and no DNP parts. At 35 parts, this slice is small enough to inspect visually on one screen in any GPUI prototype yet exercises every real-world construct.
2. **Exercises every KiCad 10 handoff trap in one circuit:**
   - Multi-unit `(extends "LM2902")` flattening (`TL074`, 5 units split across 4 functional blocks)
   - Passive-header `±12V` power rails (`POWER` drive in ERC + post-netlist `PWR_FLAG` isolation in `.kicad_sch`)
   - Negative power rail (`-12V` downward orientation + `C2` inverted electrolytic polarity)
   - Asymmetrical 3-pin symbols (`BAT54S`, `R_Potentiometer`, `AudioJack2_SwitchT`)
   - Explicit `no_connect` (`J2.TN`) vs. normalled-to-GND (`J1.TN`)
   - All 4 BOM buckets (Basic SMD, Extended SMD, Manual THT, DNP THT) and grouped JLCPCB CSV filtering
   - Concrete domain ERC assertions (`C2` polarity, `D3` pinout, `TP*` DNP flags, exact 21-net parity, 0 KiCad ERC errors).
3. **Zero external library dependencies:** Unlike `Bravo/M7` (`PY32F071` QFN-64) or `py32-drum-sequencer` (`K8_SEQ.kicad_sym`), every symbol resolves straight from stock KiCad `10.0.1` libraries, keeping every prototype self-contained and reproducible.
