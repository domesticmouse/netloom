//! Sheet Layout state management, deterministic block-grouped auto-layout,
//! single/grouped Unit editing, undo/redo, and atomic `.layout.yaml` persistence (ADR-0001).

use std::collections::{BTreeMap, HashSet};

use netloom_core::error::CoreError;
use netloom_core::model::{Circuit, SheetLayout, UnitPlacement};
use netloom_core::persistence::BoardStore;

use crate::geometry::{SCHEMATIC_GRID_MM, rotate_step_90, snap_to_grid};

/// Horizontal spacing between Units within a Block column during auto-layout (mm).
const AUTO_COL_PITCH_MM: f64 = 33.02; // 26 * 1.27 mm
/// Vertical spacing between Units within a Block row during auto-layout (mm).
const AUTO_ROW_PITCH_MM: f64 = 27.94; // 22 * 1.27 mm
/// Gap between adjacent Block clusters during auto-layout (mm).
const BLOCK_GAP_MM: f64 = 30.48; // 24 * 1.27 mm
/// Maximum number of columns inside a single Block cluster.
const MAX_COLS_PER_BLOCK: usize = 4;
/// Maximum number of Block clusters per horizontal row.
const MAX_BLOCKS_PER_ROW: usize = 3;

/// In-memory Sheet Layout editor state with undo/redo and dirty tracking.
///
/// Strictly owns `<board>.layout.yaml` state and never mutates `<board>.circuit.yaml`.
#[derive(Debug, Clone)]
pub struct LayoutState {
    layout: SheetLayout,
    dirty: bool,
    version: u64,
    undo_stack: Vec<SheetLayout>,
    redo_stack: Vec<SheetLayout>,
}

impl LayoutState {
    /// Initializes `LayoutState` from an optional persisted `SheetLayout`, filling in
    /// deterministic block-grouped placements for any Units not yet present in the sidecar.
    ///
    /// If `existing` was `None` or missing placements, `dirty` starts as `false` until the
    /// user explicitly moves or rotates a Unit (or saves).
    pub fn from_circuit(circuit: &Circuit, existing: Option<SheetLayout>) -> Self {
        let layout = ensure_all_units_placed(circuit, existing);
        Self {
            layout,
            dirty: false,
            version: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Returns the current `SheetLayout`.
    pub const fn layout(&self) -> &SheetLayout {
        &self.layout
    }

    /// Returns `true` if there are unsaved Sheet Layout changes.
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Monotonic version counter incremented on every layout change (used for `SceneCache` invalidation).
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// Returns the placement for `unit_id`, if present.
    pub fn placement(&self, unit_id: &str) -> Option<UnitPlacement> {
        self.layout.units.get(unit_id).copied()
    }

    /// Snapshots the current `SheetLayout` for drag-grouped undo before a live drag begins.
    pub fn snapshot(&self) -> SheetLayout {
        self.layout.clone()
    }

    /// Updates positions for one or more Units during an active drag without pushing to undo yet.
    ///
    /// Coordinates are snapped to [`SCHEMATIC_GRID_MM`]. Returns `true` if any coordinate changed.
    pub fn set_unit_positions_snapped(&mut self, updates: &[(String, f64, f64)]) -> bool {
        let mut changed = false;
        for (unit_id, raw_x, raw_y) in updates {
            let x = snap_to_grid(*raw_x, SCHEMATIC_GRID_MM);
            let y = snap_to_grid(*raw_y, SCHEMATIC_GRID_MM);
            if let Some(placement) = self.layout.units.get_mut(unit_id)
                && ((placement.x - x).abs() > 1e-6 || (placement.y - y).abs() > 1e-6)
            {
                placement.x = x;
                placement.y = y;
                changed = true;
            }
        }
        if changed {
            self.dirty = true;
            self.version += 1;
        }
        changed
    }

    /// Translates all specified Units by `(dx, dy)` in a single undoable step, snapped to grid.
    pub fn move_units_by(&mut self, unit_ids: &[String], dx: f64, dy: f64) -> bool {
        if unit_ids.is_empty() {
            return false;
        }
        let before = self.layout.clone();
        let updates: Vec<(String, f64, f64)> = unit_ids
            .iter()
            .filter_map(|id| {
                self.layout
                    .units
                    .get(id)
                    .map(|p| (id.clone(), p.x + dx, p.y + dy))
            })
            .collect();
        if self.set_unit_positions_snapped(&updates) {
            self.commit_drag_snapshot(before);
            true
        } else {
            false
        }
    }

    /// Commits a previously captured pre-drag snapshot onto the undo stack if the layout changed.
    pub fn commit_drag_snapshot(&mut self, before: SheetLayout) {
        if before != self.layout {
            self.undo_stack.push(before);
            self.redo_stack.clear();
            self.dirty = true;
        }
    }

    /// Rotates all specified Units counter-clockwise by 90 degrees (`R` key) as one undoable step.
    pub fn rotate_units(&mut self, unit_ids: &[String]) -> bool {
        if unit_ids.is_empty() {
            return false;
        }
        let before = self.layout.clone();
        let mut changed = false;
        for unit_id in unit_ids {
            if let Some(placement) = self.layout.units.get_mut(unit_id) {
                placement.rotation_deg = rotate_step_90(placement.rotation_deg);
                changed = true;
            }
        }
        if changed {
            self.undo_stack.push(before);
            self.redo_stack.clear();
            self.dirty = true;
            self.version += 1;
        }
        changed
    }

    /// Undoes the most recent layout edit (`Cmd+Z`).
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.layout, prev);
        self.redo_stack.push(current);
        self.dirty = true;
        self.version += 1;
        true
    }

    /// Redoes the most recently undone layout edit (`Cmd+Shift+Z`).
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.layout, next);
        self.undo_stack.push(current);
        self.dirty = true;
        self.version += 1;
        true
    }

    /// Atomically saves the current `SheetLayout` to `<board>.layout.yaml` via `BoardStore`,
    /// leaving `<board>.circuit.yaml` untouched (ADR-0001).
    pub fn save(&mut self, store: &BoardStore) -> Result<(), CoreError> {
        store.save_layout(&self.layout)?;
        self.dirty = false;
        Ok(())
    }

    /// Synchronizes unit placements after a live `Circuit` mutation: keeps all existing
    /// placements untouched, prunes placements for removed Units, and deterministically places
    /// any newly added Units. Always bumps `version` so `SceneCache` rebuilds cleanly.
    ///
    /// Returns `true` if the `SheetLayout` map itself changed.
    pub fn sync_with_circuit(&mut self, circuit: &Circuit) -> bool {
        let valid_units: HashSet<&str> = circuit
            .components
            .iter()
            .flat_map(|c| c.units.iter().map(|u| u.id.as_str()))
            .collect();
        let mut pruned = self.layout.clone();
        pruned
            .units
            .retain(|unit_id, _| valid_units.contains(unit_id.as_str()));
        let next = ensure_all_units_placed(circuit, Some(pruned));
        let changed = next != self.layout;
        self.layout = next;
        self.version += 1;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Replaces the active `SheetLayout` during unified `UndoHistory` undo/redo and bumps
    /// `version` so `SceneCache` incrementally re-routes affected wires.
    pub fn replace_layout(&mut self, layout: SheetLayout, dirty: bool) {
        self.layout = layout;
        self.dirty = dirty;
        self.version += 1;
    }

    /// Clears the layout dirty flag without writing (used when unified undo returns to saved state).
    pub const fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }
}

/// Ensures every `Unit` in `circuit` has a deterministic `UnitPlacement` in the returned
/// `SheetLayout`, preserving any placements already present in `existing`.
pub fn ensure_all_units_placed(circuit: &Circuit, existing: Option<SheetLayout>) -> SheetLayout {
    let mut layout = existing.unwrap_or_default();

    // Collect ordered block names from the Circuit, plus an unassigned bucket.
    let mut block_order: Vec<Option<String>> = circuit
        .blocks
        .iter()
        .map(|b| Some(b.name.clone()))
        .collect();
    let known_blocks: HashSet<&str> = circuit.blocks.iter().map(|b| b.name.as_str()).collect();

    // Group units by block while preserving component/unit order.
    let mut grouped: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for component in &circuit.components {
        for unit in &component.units {
            if let Some(ref b) = unit.block
                && !known_blocks.contains(b.as_str())
                && !block_order.contains(&Some(b.clone()))
            {
                block_order.push(Some(b.clone()));
            }
            grouped
                .entry(unit.block.clone())
                .or_default()
                .push(unit.id.clone());
        }
    }
    if grouped.contains_key(&None) {
        block_order.push(None);
    }

    // Place blocks in a clean multi-row grid; only assign coordinates to units not yet placed.
    let mut cursor_x = 0.0_f64;
    let mut cursor_y = 0.0_f64;
    let mut row_max_height = 0.0_f64;
    let mut blocks_in_row = 0_usize;

    for block_key in block_order {
        let Some(unit_ids) = grouped.get(&block_key) else {
            continue;
        };
        if unit_ids.is_empty() {
            continue;
        }

        let cols = unit_ids.len().clamp(1, MAX_COLS_PER_BLOCK);
        let rows = unit_ids.len().div_ceil(cols);
        #[allow(clippy::cast_precision_loss)]
        let block_width = (cols as f64) * AUTO_COL_PITCH_MM;
        #[allow(clippy::cast_precision_loss)]
        let block_height = (rows as f64) * AUTO_ROW_PITCH_MM;

        if blocks_in_row >= MAX_BLOCKS_PER_ROW {
            cursor_x = 0.0;
            cursor_y += row_max_height + BLOCK_GAP_MM;
            row_max_height = 0.0;
            blocks_in_row = 0;
        }

        for (idx, unit_id) in unit_ids.iter().enumerate() {
            if layout.units.contains_key(unit_id) {
                continue;
            }
            let col = idx % cols;
            let row = idx / cols;
            #[allow(clippy::cast_precision_loss)]
            let raw_x = cursor_x + (col as f64) * AUTO_COL_PITCH_MM;
            #[allow(clippy::cast_precision_loss)]
            let raw_y = cursor_y + (row as f64) * AUTO_ROW_PITCH_MM;

            layout.units.insert(
                unit_id.clone(),
                UnitPlacement {
                    x: snap_to_grid(raw_x, SCHEMATIC_GRID_MM),
                    y: snap_to_grid(raw_y, SCHEMATIC_GRID_MM),
                    rotation_deg: 0,
                    mirror_x: false,
                    mirror_y: false,
                },
            );
        }

        cursor_x += block_width + BLOCK_GAP_MM;
        row_max_height = row_max_height.max(block_height);
        blocks_in_row += 1;
    }

    layout
}
