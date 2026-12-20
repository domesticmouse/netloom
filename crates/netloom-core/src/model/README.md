# model

## Overview
Defines the layout-free electrical `Circuit` domain model (`mod.rs`) and the strictly separate optional 2D `SheetLayout` sidecar model (`layout.rs`). All domain types derive `serde::Serialize`, `serde::Deserialize`, and `schemars::JsonSchema` for YAML/JSON persistence and protocol schema generation.

## Interface
- `pub mod layout` (`[mod.rs:layout]`) — Re-exports `LAYOUT_SCHEMA_VERSION`, `Point2D`, `SheetLayout`, `UnitPlacement`, and `WireHint`.
- `pub const CIRCUIT_SCHEMA_VERSION: u32 = 1` (`[mod.rs:CIRCUIT_SCHEMA_VERSION]`) — Schema version for serialized `Circuit` documents.
- `pub struct Circuit` (`[mod.rs:Circuit]`) — Root electrical document (`schema_version`, `name`, `revision`, `blocks`, `components`, `nets`, `erc_waivers`, `review_pins`) with `Circuit::new(name)`.
- `pub struct Block` (`[mod.rs:Block]`) — Functional stage/group (`id`, `name`, `parent_block`, `description`) with `Block::new(name, parent_block, description)`.
- `pub enum AssemblyBucket` (`[mod.rs:AssemblyBucket]`) — `{ BasicSmd, ExtendedSmd, ManualTht, Dnp }` with `AssemblyBucket::as_str`.
- `pub struct Sourcing` (`[mod.rs:Sourcing]`) — Nine optional sourcing metadata fields (`lcsc`, `mpn`, `manufacturer`, `vendor`, `vendor_sku`, `product_url`, `datasheet_url`, `datasheet_path`, `notes`) with `Sourcing::is_empty`.
- `pub struct Component` (`[mod.rs:Component]`) — Circuit component (`id`, `refdes`, `symbol_id`, `value`, `footprint`, `assembly_bucket`, `sourcing`, `units`) with `Component::new`.
- `pub struct Unit` (`[mod.rs:Unit]`) — Multi-unit component slot (`id`, `unit_number`, `name`, `block`, `pins`) with `Unit::new`.
- `pub enum PinElectricalType` (`[mod.rs:PinElectricalType]`) — 12 KiCad electrical types (`Input`, `Output`, `Bidirectional`, `TriState`, `Passive`, `Free`, `Unspecified`, `PowerIn`, `PowerOut`, `OpenCollector`, `OpenEmitter`, `NoConnect`) with `PinElectricalType::as_str`.
- `pub enum PinState` (`[mod.rs:PinState]`) — `{ Floating, Connected { net: String }, NoConnect }`.
- `pub struct Pin` (`[mod.rs:Pin]`) — Component pin (`number`, `name`, `electrical_type`, `state`) with `Pin::new`.
- `pub enum PowerRailDrive` (`[mod.rs:PowerRailDrive]`) — `{ Internal, External }` (`snake_case`, defaults to `Internal`, with `as_str` and `Display`).
- `pub struct PowerRail` (`[mod.rs:PowerRail]`) — Power rail metadata (`drive: PowerRailDrive`, `#[serde(deny_unknown_fields)]`).
- `pub struct Net` (`[mod.rs:Net]`) — Electrical net (`id`, `name`, `net_class`, `power_rail`) with `Net::new` and `Net::power_rail`.
- `pub struct ErcWaiver` (`[mod.rs:ErcWaiver]`) — Explicit ERC rule waiver (`id`, `rule`, `target`, `rationale`, `author`) with `ErcWaiver::new`.
- `pub enum ReviewTarget` (`[mod.rs:ReviewTarget]`) — `{ Circuit, Block { id }, Component { id }, Unit { id }, Pin { component_id, pin_number }, Net { id } }`.
- `pub struct ReviewMessage` (`[mod.rs:ReviewMessage]`) — Review thread entry (`author`, `body`).
- `pub struct ReviewPin` (`[mod.rs:ReviewPin]`) — Anchored review discussion (`id`, `target`, `owner`, `resolved`, `orphaned`, `messages`) with `ReviewPin::new`.
- `pub const LAYOUT_SCHEMA_VERSION: u32 = 1` (`[layout.rs:LAYOUT_SCHEMA_VERSION]`) — Schema version for serialized `SheetLayout` sidecars.
- `pub struct SheetLayout` (`[layout.rs:SheetLayout]`) — Optional 2D layout sidecar (`schema_version`, `units`, `wire_hints`, `review_pin_anchors`) implementing `Default`.
- `pub struct Point2D` (`[layout.rs:Point2D]`) — 2D schematic coordinate (`x: f64`, `y: f64`).
- `pub struct UnitPlacement` (`[layout.rs:UnitPlacement]`) — Unit position and orientation (`x`, `y`, `rotation_deg`, `mirror_x`, `mirror_y`).
- `pub struct WireHint` (`[layout.rs:WireHint]`) — Optional net routing waypoints (`net`, `waypoints`).

## Invariants
- `Circuit::new` initializes `schema_version` to `CIRCUIT_SCHEMA_VERSION` (`1`), `revision` to `0`, and all `Vec` fields empty; serde defaults `schema_version` to `CIRCUIT_SCHEMA_VERSION` and skips serializing empty `Vec` fields (`[mod.rs:Circuit]`, `[mod.rs:Circuit::new]`).
- Entity constructors assign prefixed ULIDs via `crate::id::new_id` (`blk`, `cmp`, `unt`, `net`, `wvr`, `rpn`) (`[mod.rs:Block::new]`, `[mod.rs:Component::new]`, `[mod.rs:Unit::new]`, `[mod.rs:Net::new]`, `[mod.rs:Net::power_rail]`, `[mod.rs:ErcWaiver::new]`, `[mod.rs:ReviewPin::new]`).
- `Pin::new` always initializes `Pin::state` to `PinState::Floating`; `PinElectricalType` defaults to `Passive` and `PinState` defaults to `Floating` (`[mod.rs:Pin::new]`, `[mod.rs:PinElectricalType]`, `[mod.rs:PinState]`).
- `AssemblyBucket` and `PinElectricalType` serialize as `snake_case`; `PinState` and `ReviewTarget` serialize as internally tagged (`tag = "kind"`, `rename_all = "snake_case"`) (`[mod.rs:AssemblyBucket]`, `[mod.rs:PinElectricalType]`, `[mod.rs:PinState]`, `[mod.rs:ReviewTarget]`).
- `Component` skips serializing `sourcing` when `Sourcing::is_empty(&self)` is true (`[mod.rs:Component]`).
- `ReviewPin::new` initializes `resolved = false`, `orphaned = false`, and `messages` with a single initial `ReviewMessage` (`[mod.rs:ReviewPin::new]`).
- `SheetLayout` defaults `schema_version` to `LAYOUT_SCHEMA_VERSION` (`1`) in both `Default::default` and serde deserialization, stores `units` and `review_pin_anchors` in `BTreeMap` for deterministic ordering, and skips serializing empty maps/vectors (`[layout.rs:SheetLayout]`).

## Side Effects
- Entity constructors invoke `crate::id::new_id` to generate non-deterministic ULIDs (`[mod.rs:Block::new]`, `[mod.rs:Component::new]`, `[mod.rs:Unit::new]`, `[mod.rs:Net::new]`, `[mod.rs:Net::power_rail]`, `[mod.rs:ErcWaiver::new]`, `[mod.rs:ReviewPin::new]`). No I/O, filesystem, or network side effects exist in `model/`.

## Verification
- Run: `cargo test -p netloom-core`
