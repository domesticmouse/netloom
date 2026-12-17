# Circuit Capture

The domain of capturing electronic circuits — their functional structure, components, electrical connectivity, fabrication metadata, electrical validation, and collaborative review — for deterministic handoff to KiCad 10 and PCB assembly.

## Structure & Connectivity

**Circuit**:
The complete layout-free electrical design for a board, owning all **Components**, **Blocks**, **Nets**, **ERC Waivers**, and **Review Pins**.
_Avoid_: Board, netlist, schematic, project

**Symbol Definition**:
An immutable, flattened catalog specification (identified by its KiCad library ID) that defines a **Component**'s **Units**, **Pin** numbers and names, and **Pin** electrical types.
_Avoid_: Library part, schematic symbol, template

**Block**:
A named functional grouping within a **Circuit** (which may contain nested child **Blocks**) that organizes **Units** by role, such as `power_supply` or `input_preamp`.
_Avoid_: Subcircuit, group, module

**Component**:
A single physical electronic item in a **Circuit** instantiated from a **Symbol Definition**, with one reference designator, footprint, **Assembly Bucket**, and sourcing record, eagerly owning all of its **Units**.
_Avoid_: Part, device, element

**Unit**:
One functional sub-element of a **Component** (such as a single op-amp or the power section of a quad op-amp) that belongs to at most one **Block** and owns a subset of the **Component**'s **Pins**.
_Avoid_: Gate, section, symbol instance

**Pin**:
An electrical connection point on a **Unit**, identified by its unit and pin number, with an electrical type and a connection state: attached to a **Net**, floating, or marked **No-Connect**.
_Avoid_: Pad, terminal, port, lead

**No-Connect**:
An explicit state on a **Pin** indicating it is intentionally left unconnected, distinguishing deliberate omission from an accidental wiring gap.
_Avoid_: NC net, dangling pin

**Net**:
A named electrical connection joining **Pins** across a **Circuit**, optionally carrying a net class.
_Avoid_: Wire, node, signal, trace

**Power Rail**:
A **Net** designated to distribute power (such as `+12V`, `-12V`, or `GND`), optionally marked as externally driven so passive power-entry connectors satisfy **ERC** and emit isolated `PWR_FLAG` markers on KiCad export.
_Avoid_: Supply, power net

## Fabrication & Sourcing

**Assembly Bucket**:
One of four fabrication classifications for a **Component** — Basic SMD, Extended SMD, Manual THT, or DNP — serving as the single source of truth for KiCad fabrication flags and BOM filtering.
_Avoid_: BOM category, part class, JLCPCB tier

## Presentation

**Sheet Layout**:
An optional 2D visual arrangement of **Units**, **Nets**, and **Review Pins** kept strictly separate from the **Circuit** so editing or regenerating visual layout can never alter electrical connectivity or BOM output.
_Avoid_: Schematic, diagram, canvas state

## Validation & Review

**ERC**:
Electrical Rules Check — the deterministic evaluation of a **Circuit**'s connectivity, pin electrical types, power drive, and required metadata.
_Avoid_: Lint, static analysis

**ERC Diagnostic**:
A computed finding produced by **ERC** (such as a floating **Pin**, undriven **Power Rail**, or conflicting outputs), derived on demand from the current **Circuit** state.
_Avoid_: Check error, validation warning

**ERC Waiver**:
A persisted record excusing a specific **ERC Diagnostic** with an explicit human or agent rationale.
_Avoid_: Ignore, suppression, override

**Review Pin**:
A persisted, non-electrical discussion thread anchored to a semantic target in the **Circuit** (with an optional position in a **Sheet Layout** and an optional human/agent owner), preserved as orphaned if its target is deleted and excluded from KiCad and BOM exports.
_Avoid_: Comment, sticky note, annotation
