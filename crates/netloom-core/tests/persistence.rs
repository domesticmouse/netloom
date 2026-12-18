//! Integration tests for three-file atomic locked persistence.

use std::fs;

use netloom_core::model::{
    AssemblyBucket, Block, Circuit, Component, Net, Pin, PinElectricalType, SheetLayout, Sourcing,
    Unit, UnitPlacement,
};
use netloom_core::persistence::{CircuitPaths, CircuitStore, EMPTY_SYMBOL_LIB};
use tempfile::TempDir;

#[test]
fn circuit_paths_resolves_all_three_sibling_files_and_lockfile() {
    let from_yaml = CircuitPaths::from_path("/tmp/circuits/env_follower.circuit.yaml");
    let from_stem = CircuitPaths::from_path("/tmp/circuits/env_follower");

    assert_eq!(from_yaml, from_stem);
    assert_eq!(
        from_yaml.circuit_yaml.to_string_lossy(),
        "/tmp/circuits/env_follower.circuit.yaml"
    );
    assert_eq!(
        from_yaml.symbols_kicad_sym.to_string_lossy(),
        "/tmp/circuits/env_follower.symbols.kicad_sym"
    );
    assert_eq!(
        from_yaml.layout_yaml.to_string_lossy(),
        "/tmp/circuits/env_follower.layout.yaml"
    );
    assert_eq!(
        from_yaml.lock_file.to_string_lossy(),
        "/tmp/circuits/env_follower.circuit.yaml.lock"
    );
    assert_eq!(from_yaml.circuit_name(), "env_follower");
}

#[test]
fn save_and_load_circuit_round_trips_atomically_with_sibling_lock() {
    let dir = TempDir::new().expect("create temp dir");
    let store = CircuitStore::new(dir.path().join("demo.circuit.yaml"));

    let mut circuit = Circuit::new("demo");
    circuit.revision = 3;
    circuit.blocks.push(Block::new("input", None, None));
    circuit.nets.push(Net::new("SIG_IN", None));
    circuit.components.push(Component::new(
        "R1",
        "Device:R",
        "10k",
        Some("Resistor_SMD:R_0603_1608Metric"),
        AssemblyBucket::BasicSmd,
        Sourcing {
            lcsc: Some("C25804".into()),
            ..Sourcing::default()
        },
        vec![Unit::new(
            1,
            None,
            Some("input"),
            vec![
                Pin::new("1", "~", PinElectricalType::Passive),
                Pin::new("2", "~", PinElectricalType::Passive),
            ],
        )],
    ));

    store.save_circuit(&circuit).expect("save circuit");
    assert!(store.paths().circuit_yaml.exists());
    assert!(store.paths().lock_file.exists());

    let loaded = store.load_circuit().expect("load circuit");
    assert_eq!(circuit, loaded);

    // Optional layout is absent by default
    assert!(store.load_layout().expect("load absent layout").is_none());
}

#[test]
fn editing_or_deleting_layout_never_alters_circuit_file() {
    let dir = TempDir::new().expect("create temp dir");
    let store = CircuitStore::new(dir.path().join("env_follower"));

    let circuit = Circuit::new("env_follower");
    store.save_circuit(&circuit).expect("save circuit");
    store
        .save_symbols(EMPTY_SYMBOL_LIB)
        .expect("save symbol lockfile");

    let original_circuit_bytes = fs::read(&store.paths().circuit_yaml).expect("read circuit bytes");

    let mut layout = SheetLayout::default();
    layout.units.insert(
        "unt_01jtest".into(),
        UnitPlacement {
            x: 10.0,
            y: 20.0,
            rotation_deg: 0,
            mirror_x: false,
            mirror_y: false,
        },
    );
    store.save_layout(&layout).expect("save layout");

    let loaded_layout = store
        .load_layout()
        .expect("load layout")
        .expect("layout should exist");
    assert_eq!(layout, loaded_layout);

    // Delete layout and verify circuit + symbols are untouched
    fs::remove_file(&store.paths().layout_yaml).expect("remove layout");
    let after_bytes = fs::read(&store.paths().circuit_yaml).expect("read circuit bytes after");
    assert_eq!(original_circuit_bytes, after_bytes);
    assert_eq!(
        store.load_symbols().expect("load symbols").as_deref(),
        Some(EMPTY_SYMBOL_LIB)
    );
}
