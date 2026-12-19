//! Native macOS `netloom-gui` library: pure-Rust KiCad 10 `.kicad_sym` vector geometry,
//! Sheet Layout editing state, cached orthogonal A* wire router, corner minimap,
//! click-to-select / Net-illumination state, camera projection, scene cache, and GPUI canvas.

pub mod app;
pub mod camera;
pub mod canvas;
pub mod drawers;
pub mod focus;
pub mod geometry;
pub mod hud;
pub mod ipc;
pub mod launcher;
pub mod layout_state;
pub mod minimap;
mod overlays;
pub mod palette;
pub mod router;
pub mod scene;
pub mod selection;
pub mod session;
pub mod viewport;
pub mod watcher;
