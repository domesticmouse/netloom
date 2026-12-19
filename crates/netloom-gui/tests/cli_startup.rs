//! Subprocess CLI fail-fast tests and empty-circuit startup verification for `netloom-gui`.

use std::fs;
use std::process::Command;

use netloom_core::persistence::CircuitStore;
use netloom_gui::app::LoadedCircuit;
use netloom_gui::camera::Camera;
use netloom_gui::minimap::{MINIMAP_HEIGHT_PX, MINIMAP_WIDTH_PX, MinimapTransform};
use netloom_gui::session::DocumentSession;

fn gui_bin() -> &'static str {
    env!("CARGO_BIN_EXE_netloom-gui")
}

#[test]
fn bare_netloom_gui_in_empty_dir_fails_fast_with_zero_disk_writes() {
    let dir = tempfile::tempdir().unwrap();

    let out = Command::new(gui_bin())
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        out.stdout,
        Vec::<u8>::new(),
        "expected empty stdout, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("netloom-gui: circuit file not found: main.circuit.yaml"));
    assert!(stderr.contains("hint: run 'netloom init' to create it"));

    let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(
        entries.len(),
        0,
        "directory must remain empty (no .lock files), found {entries:?}"
    );
}

#[test]
fn missing_nested_path_fails_fast_without_creating_parent_dir() {
    let dir = tempfile::tempdir().unwrap();

    let out = Command::new(gui_bin())
        .current_dir(dir.path())
        .arg("typodir/board.circuit.yaml")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(out.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("typodir/board.circuit.yaml"));
    assert!(
        stderr
            .contains("hint: run 'netloom --circuit typodir/board.circuit.yaml init' to create it")
    );
    assert!(
        !dir.path().join("typodir").exists(),
        "missing-file failure must not create nonexistent parent directories"
    );
}

#[test]
fn malformed_circuit_yaml_fails_without_init_hint() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("main.circuit.yaml"), ":::bad yaml[[[").unwrap();

    let out = Command::new(gui_bin())
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("netloom-gui:"));
    assert!(
        !stderr.contains("netloom init"),
        "malformed YAML must not suggest netloom init: {stderr}"
    );
}

#[test]
fn invalid_dot_and_directory_paths_fail_without_creating_lockfiles() {
    let dir = tempfile::tempdir().unwrap();

    for bad in [".", "..", "foo/."] {
        let out = Command::new(gui_bin())
            .current_dir(dir.path())
            .arg(bad)
            .output()
            .unwrap();
        assert!(!out.status.success(), "expected {bad:?} to fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("netloom-gui: validation error:"));
        assert!(
            !stderr.contains("netloom init"),
            "invalid path must not suggest netloom init: {stderr}"
        );
    }

    let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(
        entries.len(),
        0,
        "must leave directory empty, found {entries:?}"
    );
}

#[test]
fn newly_created_empty_circuit_loads_through_session_scene_and_camera() {
    let dir = tempfile::tempdir().unwrap();
    let circuit_path = dir.path().join("main.circuit.yaml");
    let store = CircuitStore::try_new(&circuit_path).unwrap();
    store.create_circuit(false).unwrap();

    let loaded = LoadedCircuit::open(&circuit_path).unwrap();
    let session = DocumentSession::new(
        loaded.store,
        loaded.circuit,
        loaded.symbols,
        loaded.layout_state,
    )
    .unwrap();
    let bounds = session.scene.world_bounds;
    assert!(bounds.min_x.is_finite() && bounds.max_x.is_finite());
    assert!(bounds.min_y.is_finite() && bounds.max_y.is_finite());

    let mut camera = Camera::default();
    camera.fit_world(bounds, 1280.0, 800.0);
    assert!(camera.zoom.is_finite() && camera.zoom > 0.0);
    assert!(camera.pan_x.is_finite() && camera.pan_y.is_finite());

    let minimap = MinimapTransform::new(
        bounds,
        f64::from(MINIMAP_WIDTH_PX),
        f64::from(MINIMAP_HEIGHT_PX),
    );
    assert!(minimap.scale.is_finite() && minimap.scale > 0.0);
}
