# Circuit Owns Components While Blocks Own Units

A **Circuit** owns **Components** (identity, reference designator, footprint, **Assembly Bucket**, and sourcing metadata), while **Blocks** own individual **Units** (at most one **Block** per **Unit**), and instantiating a **Component** eagerly creates all of its **Units**.

## Considered Options

- **Blocks own whole Components (SKiDL `@subcircuit` style)**: Forces multi-unit ICs like a quad op-amp (`TL074`) to either live orphaned at the top level and be threaded as globals across subcircuits, or be awkwardly duplicated across blocks.
- **Circuit owns Components; Blocks own Units (chosen)**: Single-unit components simply place their sole **Unit** in a **Block**, while multi-unit ICs (`U1A`–`U1E`) place each unit in the functional **Block** where it operates (`power_supply`, `input_preamp`, `precision_fwr`, `rect_output`) while keeping one BOM line and one reference designator.

## Consequences

- Every unit of a multi-unit IC is accounted for immediately on creation, so **ERC** catches unused or unassigned units rather than silently dropping them.
- Moving a **Unit** between **Blocks** is a pure organizational change that never duplicates or splits a physical **Component**.
