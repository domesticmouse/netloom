# netloom-gui

## Overview

Native macOS GPUI desktop application and library crate (`netloom-gui`) for interactive schematic viewing, snapped `SheetLayout` editing, incremental orthogonal wire routing, ERC/Review Pin inspection, external file synchronization, and single-instance `AF_UNIX` IPC integration with `netloom-core`.

## Subdirectories & Boundaries

- `src`: [./src/README.md](./src/README.md) - Core library and binary implementation covering geometry, camera, scene cache, orthogonal A\* wire router, GPUI canvas/minimap/overlays, selection/focus/palette/HUD/drawers, unified `DocumentSession` undo/redo, debounced BLAKE3 file watcher, and `AF_UNIX` NDJSON IPC server.
