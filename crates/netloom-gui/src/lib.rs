//! Native macOS `netloom-gui` library: pure-Rust KiCad 10 `.kicad_sym` vector geometry,
//! Sheet Layout editing state, cached orthogonal A* wire router, corner minimap,
//! click-to-select / Net-illumination state, camera projection, scene cache, and GPUI canvas.

pub mod app;
pub mod camera;
pub mod canvas;
pub mod geometry;
pub mod layout_state;
pub mod minimap;
pub mod router;
pub mod scene;
pub mod selection;
