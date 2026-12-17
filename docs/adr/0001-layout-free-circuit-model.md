# Keep Circuit Strictly Layout-Free with a Separate Optional Sheet Layout

We keep the **Circuit** domain model strictly layout-free — owning only electrical connectivity, logical **Blocks**, **Components**, **Units**, **Pins**, **Nets**, **ERC Waivers**, and **Review Pins** — and isolate all 2D coordinates, rotations, and wire routing in a separate optional **Sheet Layout** layer keyed by entity IDs.

## Considered Options

- **Fused schematic model (KiCad `.kicad_sch` style)**: Store symbol coordinates, wire segments, junctions, and electrical identity together. Rejected because non-canvas UIs (tables, trees, netlist editors) and AGY CLI edits would have to maintain 2D geometry invariants on every electrical mutation, and auto-layout regeneration could accidentally alter connectivity.
- **Layout-free Circuit + optional Sheet Layout (chosen)**: Electrical truth lives in **Circuit** alone; **Sheet Layout** can be absent, auto-generated for `.kicad_sch` export, or edited by a canvas UI without ever affecting connectivity, ERC, or BOM output.

## Consequences

- Deleting or regenerating a **Sheet Layout** is guaranteed to preserve 100% netlist and BOM parity.
- Visual **Review Pin** coordinates are optional hints in **Sheet Layout**, while the pin's canonical anchor remains its semantic **Circuit** entity ID.
