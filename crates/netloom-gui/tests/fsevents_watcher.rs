//! Phase 2 Issue #11 Verification Gate: Zero-Tokio macOS `FSEvents` external-edit watcher,
//! `BLAKE3` content-hash self-write suppression, clean auto-reload, and dirty-state conflict
//! detection + Reload/Keep resolution without data loss.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use netloom_core::model::{
    AssemblyBucket, Component, Net, Pin, PinElectricalType, PinState, Sourcing, Unit,
};
use netloom_core::persistence::{CircuitPaths, CircuitStore};
use netloom_core::protocol::{
    BatchOp, PinSpec, QueryValue, Request, ResponseData, ReviewPinAction, ReviewTargetSpec,
    UnitSpec,
};
use netloom_gui::drawers::DrawerState;
use netloom_gui::minimap::{MINIMAP_HEIGHT_PX, MINIMAP_WIDTH_PX, MinimapTransform};
use netloom_gui::selection::SelectionState;
use netloom_gui::session::{DocumentSession, ExternalSyncAction};
use netloom_gui::watcher::{
    CircuitFileHashes, CircuitFileWatcher, WatchedFileKind, event_touches_watched_circuit,
    inspect_disk_changes,
};
use tempfile::TempDir;

fn fixture_board_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml")
}

fn copy_u1_fixture_to(dir: &Path) -> PathBuf {
    let src_dir = fixture_board_path()
        .parent()
        .expect("fixture dir")
        .to_path_buf();
    for file_name in [
        "envelope_follower_u1.circuit.yaml",
        "envelope_follower_u1.symbols.kicad_sym",
        "envelope_follower_u1.layout.yaml",
    ] {
        let src = src_dir.join(file_name);
        if src.exists() {
            fs::copy(&src, dir.join(file_name)).expect("copy fixture file");
        }
    }
    dir.join("envelope_follower_u1.circuit.yaml")
}

fn add_resistor_batch_request(refdes: &str, value: &str, net_name: Option<&str>) -> Request {
    let mut ops = vec![BatchOp::AddComponent {
        refdes: refdes.to_owned(),
        symbol_id: "Device:R".to_owned(),
        value: value.to_owned(),
        footprint: Some("Resistor_SMD:R_0603_1608Metric".to_owned()),
        assembly_bucket: AssemblyBucket::BasicSmd,
        sourcing: Sourcing {
            lcsc: Some("C25804".to_owned()),
            vendor: Some("LCSC".to_owned()),
            ..Sourcing::default()
        },
        units: vec![UnitSpec {
            unit_number: 1,
            name: None,
            block: Some("input_preamp".to_owned()),
            pins: vec![
                PinSpec {
                    number: "1".to_owned(),
                    name: "~".to_owned(),
                    electrical_type: PinElectricalType::Passive,
                },
                PinSpec {
                    number: "2".to_owned(),
                    name: "~".to_owned(),
                    electrical_type: PinElectricalType::Passive,
                },
            ],
        }],
    }];

    if let Some(net) = net_name {
        ops.push(BatchOp::AddNet {
            name: net.to_owned(),
            net_class: None,
            power_rail: None,
        });
        ops.push(BatchOp::ConnectPin {
            pin: format!("{refdes}.1"),
            net: net.to_owned(),
        });
        ops.push(BatchOp::ConnectPin {
            pin: format!("{refdes}.2"),
            net: "GND".to_owned(),
        });
    }

    Request::Batch {
        save: false,
        expected_revision: None,
        ops,
    }
}

fn wait_for_watcher_signal(rx: &async_channel::Receiver<()>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if rx.try_recv().is_ok() {
            while rx.try_recv().is_ok() {}
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn query_component_exists(session: &mut DocumentSession, refdes: &str) -> bool {
    let resp = session.handle_ipc_request(Request::Query {
        sql: format!("SELECT COUNT(*) FROM components WHERE refdes = '{refdes}'"),
    });
    assert!(resp.ok, "SQLite query failed: {:?}", resp.error);
    match resp.data {
        Some(ResponseData::Query(q)) => matches!(
            q.rows.first().and_then(|r| r.first()),
            Some(QueryValue::Integer(n)) if *n == 1
        ),
        other => panic!("unexpected query response: {other:?}"),
    }
}

#[test]
fn blake3_self_write_suppression_across_cmd_s_save_and_batch_save() {
    let tmp = TempDir::new().expect("tempdir");
    let board_path = copy_u1_fixture_to(tmp.path());
    let mut session = DocumentSession::open(&board_path).expect("open session");
    let (_watcher, rx) =
        CircuitFileWatcher::start(session.store.paths().clone(), Duration::from_millis(50))
            .expect("start FSEvents watcher");

    // Allow FSEvents stream to settle before making mutations.
    std::thread::sleep(Duration::from_millis(120));
    while rx.try_recv().is_ok() {}

    // 1. Live IPC `batch --save` equivalent: Batch mutation followed by Request::Save.
    let batch_resp = session.handle_ipc_request(add_resistor_batch_request(
        "R_SELF1",
        "10k",
        Some("SELF_NET_1"),
    ));
    assert!(batch_resp.ok);
    assert!(session.is_dirty());

    let save_resp = session.handle_ipc_request(Request::Save);
    assert!(save_resp.ok);
    assert!(!session.is_dirty());

    // Wait for FSEvents to fire for our own save, then verify BLAKE3 suppresses it completely.
    let _got_event = wait_for_watcher_signal(&rx, Duration::from_secs(2));
    let outcome = inspect_disk_changes(session.store.paths(), &session.last_synced_hashes());
    let action = session.apply_disk_check(outcome);
    assert_eq!(action, ExternalSyncAction::Suppressed);
    assert_eq!(session.external_reload_count(), 0);
    assert!(session.external_conflict().is_none());

    // 2. Interactive Sheet Layout edit + Cmd+S (`save_to_disk()`).
    let first_unit = session.circuit().components[0].units[0].id.clone();
    assert!(session.rotate_units(&[first_unit]));
    assert!(session.is_dirty());

    let save_res = session.save_to_disk().expect("Cmd+S save");
    assert!(save_res.saved);
    assert!(!session.is_dirty());

    let _got_event = wait_for_watcher_signal(&rx, Duration::from_secs(2));
    let outcome = inspect_disk_changes(session.store.paths(), &session.last_synced_hashes());
    assert_eq!(
        session.apply_disk_check(outcome),
        ExternalSyncAction::Suppressed
    );
    assert_eq!(session.external_reload_count(), 0);

    // 3. Metadata-only / identical-bytes touch (simulating APFS `clonefile` or `touch`) is ignored.
    let circuit_bytes = fs::read(&session.store.paths().circuit_yaml).expect("read circuit");
    fs::write(&session.store.paths().circuit_yaml, &circuit_bytes).expect("rewrite identical");
    let _got_event = wait_for_watcher_signal(&rx, Duration::from_secs(2));
    assert_eq!(
        session.check_external_disk_changes(),
        ExternalSyncAction::Suppressed
    );
    assert_eq!(session.external_reload_count(), 0);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn clean_document_auto_reloads_on_external_circuit_layout_and_symbol_edits() {
    let tmp = TempDir::new().expect("tempdir");
    let board_path = copy_u1_fixture_to(tmp.path());
    let mut session = DocumentSession::open(&board_path).expect("open session");
    let mut drawers = DrawerState::new(session.circuit());
    let mut selection = SelectionState::default();

    // Select an existing unit so we can verify selection survives clean reload.
    let kept_unit_id = session.circuit().components[0].units[0].id.clone();
    let kept_comp_id = session.circuit().components[0].id.clone();
    selection.select_unit(&kept_unit_id, &kept_comp_id, false);

    let (_watcher, rx) =
        CircuitFileWatcher::start(session.store.paths().clone(), Duration::from_millis(50))
            .expect("start FSEvents watcher");
    std::thread::sleep(Duration::from_millis(120));
    while rx.try_recv().is_ok() {}

    let external_store = CircuitStore::new(&board_path);
    let initial_refresh = session.scene_refresh_count();

    // 1. External edit to `<board>.circuit.yaml` (e.g., headless CLI or `git checkout`).
    external_store
        .transact_circuit(|circuit| {
            circuit.components.push(Component {
                id: "cmp_ext_01".to_owned(),
                refdes: "R_EXT1".to_owned(),
                symbol_id: "Device:R".to_owned(),
                value: "4.7k".to_owned(),
                footprint: Some("Resistor_SMD:R_0603_1608Metric".to_owned()),
                assembly_bucket: AssemblyBucket::BasicSmd,
                sourcing: Sourcing {
                    lcsc: Some("C23162".to_owned()),
                    vendor: Some("LCSC".to_owned()),
                    ..Sourcing::default()
                },
                units: vec![Unit {
                    id: "unt_ext_01".to_owned(),
                    unit_number: 1,
                    name: None,
                    block: Some("input_preamp".to_owned()),
                    pins: vec![
                        Pin {
                            number: "1".to_owned(),
                            name: "~".to_owned(),
                            electrical_type: PinElectricalType::Passive,
                            state: PinState::Connected {
                                net: "EXT_NET_1".to_owned(),
                            },
                        },
                        Pin {
                            number: "2".to_owned(),
                            name: "~".to_owned(),
                            electrical_type: PinElectricalType::Passive,
                            state: PinState::Connected {
                                net: "GND".to_owned(),
                            },
                        },
                    ],
                }],
            });
            circuit.nets.push(Net {
                id: "net_ext_01".to_owned(),
                name: "EXT_NET_1".to_owned(),
                net_class: None,
                power_rail: None,
            });
            circuit.revision += 1;
            Ok(((), netloom_core::persistence::PersistAction::Save))
        })
        .expect("external circuit write");

    assert!(
        wait_for_watcher_signal(&rx, Duration::from_secs(3)),
        "FSEvents should deliver notification for external .circuit.yaml write"
    );

    let outcome = inspect_disk_changes(session.store.paths(), &session.last_synced_hashes());
    let action = session.apply_disk_check(outcome);
    match action {
        ExternalSyncAction::Reloaded { changed_files } => {
            assert!(
                changed_files.iter().any(|f| f.ends_with(".circuit.yaml")),
                "expected .circuit.yaml in changed_files, got {changed_files:?}"
            );
        }
        other => panic!("expected Reloaded, got {other:?}"),
    }

    // Verify Circuit, SceneCache, A* routes, minimap transform, drawers, and :memory: SQLite synced.
    assert!(!session.is_dirty());
    assert_eq!(session.external_reload_count(), 1);
    assert!(session.scene_refresh_count() > initial_refresh);
    assert!(
        session
            .circuit()
            .components
            .iter()
            .any(|c| c.refdes == "R_EXT1")
    );
    assert!(query_component_exists(&mut session, "R_EXT1"));
    assert!(session.scene.unit_index.contains_key("unt_ext_01"));
    let minimap = MinimapTransform::try_new(
        session.scene.world_bounds,
        f64::from(MINIMAP_WIDTH_PX),
        f64::from(MINIMAP_HEIGHT_PX),
    )
    .expect("valid minimap");
    assert!(minimap.scale > 0.0);
    drawers.refresh_erc(session.circuit());
    selection.prune_for_circuit(session.circuit());
    assert!(selection.is_unit_selected(&kept_unit_id));

    // 2. External edit to `<board>.layout.yaml`.
    let mut ext_layout = session.layout_state.snapshot();
    let target_unit = kept_unit_id.clone();
    ext_layout.units.entry(target_unit.clone()).and_modify(|p| {
        p.x += 25.4;
        p.y += 12.7;
    });
    let expected_x = ext_layout.units[&target_unit].x;
    external_store
        .save_layout(&ext_layout)
        .expect("external layout write");

    assert!(
        wait_for_watcher_signal(&rx, Duration::from_secs(3)),
        "FSEvents should deliver notification for external .layout.yaml write"
    );
    let refresh_before_layout = session.scene_refresh_count();
    let action = session.check_external_disk_changes();
    match action {
        ExternalSyncAction::Reloaded { changed_files } => {
            assert!(
                changed_files.iter().any(|f| f.ends_with(".layout.yaml")),
                "expected .layout.yaml in changed_files, got {changed_files:?}"
            );
        }
        other => panic!("expected layout Reloaded, got {other:?}"),
    }
    assert!((session.layout_state.placement(&target_unit).unwrap().x - expected_x).abs() < 1e-6);
    assert!(session.scene_refresh_count() > refresh_before_layout);

    // 3. External edit to `<board>.symbols.kicad_sym`.
    let sym_raw = fs::read_to_string(&session.store.paths().symbols_kicad_sym).expect("read syms");
    let modified_sym = format!("{sym_raw}\n");
    external_store
        .save_symbols(&modified_sym)
        .expect("external symbols write");

    assert!(
        wait_for_watcher_signal(&rx, Duration::from_secs(3)),
        "FSEvents should deliver notification for external .symbols.kicad_sym write"
    );
    let action = session.check_external_disk_changes();
    match action {
        ExternalSyncAction::Reloaded { changed_files } => {
            assert!(
                changed_files
                    .iter()
                    .any(|f| f.ends_with(".symbols.kicad_sym")),
                "expected .symbols.kicad_sym in changed_files, got {changed_files:?}"
            );
        }
        other => panic!("expected symbols Reloaded, got {other:?}"),
    }
    assert_eq!(session.external_reload_count(), 3);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn dirty_document_surfaces_conflict_and_supports_keep_local_and_reload_without_data_loss() {
    let tmp = TempDir::new().expect("tempdir");
    let board_path = copy_u1_fixture_to(tmp.path());
    let mut session = DocumentSession::open(&board_path).expect("open session");

    let (_watcher, rx) =
        CircuitFileWatcher::start(session.store.paths().clone(), Duration::from_millis(50))
            .expect("start FSEvents watcher");
    std::thread::sleep(Duration::from_millis(120));
    while rx.try_recv().is_ok() {}

    // Make unsaved local GUI edits (live IPC batch + layout rotation).
    let batch_resp =
        session.handle_ipc_request(add_resistor_batch_request("R_LOCAL", "100k", None));
    assert!(batch_resp.ok);
    let first_unit = session.circuit().components[0].units[0].id.clone();
    let initial_rot = session
        .layout_state
        .placement(&first_unit)
        .unwrap()
        .rotation_deg;
    assert!(session.rotate_units(std::slice::from_ref(&first_unit)));
    assert!(session.is_dirty());

    // External process edits `<board>.circuit.yaml` on disk while GUI document is dirty.
    let external_store = CircuitStore::new(&board_path);
    external_store
        .transact_circuit(|circuit| {
            circuit.name = "external_v1".to_owned();
            circuit.revision += 1;
            Ok(((), netloom_core::persistence::PersistAction::Save))
        })
        .expect("external v1 write");

    assert!(
        wait_for_watcher_signal(&rx, Duration::from_secs(3)),
        "FSEvents should deliver notification for external edit while dirty"
    );

    let action = session.check_external_disk_changes();
    match action {
        ExternalSyncAction::ConflictDetected(conflict) => {
            assert_eq!(conflict.changed_files, vec![WatchedFileKind::Circuit]);
            assert!(conflict.summary().contains(".circuit.yaml"));
        }
        other => panic!("expected ConflictDetected, got {other:?}"),
    }

    // Verify ZERO data loss: local edits are untouched, external_v1 did NOT clobber memory.
    assert!(session.external_conflict().is_some());
    assert!(session.is_dirty());
    assert_ne!(session.circuit().name, "external_v1");
    assert!(query_component_exists(&mut session, "R_LOCAL"));
    assert_ne!(
        session
            .layout_state
            .placement(&first_unit)
            .unwrap()
            .rotation_deg,
        initial_rot
    );

    // Resolution A: "Keep Local Changes" preserves local edits and dismisses banner for v1.
    assert!(session.resolve_conflict_keep_local());
    assert!(session.external_conflict().is_none());
    assert!(session.is_dirty());
    assert!(query_component_exists(&mut session, "R_LOCAL"));
    // Re-checking disk for the same v1 state is now suppressed (no nagging banner).
    assert_eq!(
        session.check_external_disk_changes(),
        ExternalSyncAction::Suppressed
    );

    // A *newer* external edit (v2) while still dirty re-triggers the conflict banner!
    external_store
        .transact_circuit(|circuit| {
            circuit.name = "external_v2".to_owned();
            circuit.revision += 1;
            Ok(((), netloom_core::persistence::PersistAction::Save))
        })
        .expect("external v2 write");
    assert!(
        wait_for_watcher_signal(&rx, Duration::from_secs(3)),
        "FSEvents should notify on second external edit"
    );
    assert!(matches!(
        session.check_external_disk_changes(),
        ExternalSyncAction::ConflictDetected(_)
    ));
    assert!(session.external_conflict().is_some());

    // Resolution B: "Reload from Disk" loads v2 cleanly, updates SQLite, and clears dirty/conflict.
    session
        .resolve_conflict_reload()
        .expect("resolve conflict reload");
    assert!(session.external_conflict().is_none());
    assert!(!session.is_dirty());
    assert_eq!(session.circuit().name, "external_v2");
    assert!(!query_component_exists(&mut session, "R_LOCAL"));
    assert_eq!(
        session
            .layout_state
            .placement(&first_unit)
            .unwrap()
            .rotation_deg,
        initial_rot
    );

    // Also verify saving a dirty Review Pin while conflicted clears conflict and suppresses self-write.
    let pin_resp = session.handle_ipc_request(Request::ReviewPin {
        action: ReviewPinAction::Add {
            target: ReviewTargetSpec::Component {
                target: "U1".to_owned(),
            },
            author: "human".to_owned(),
            body: "Check input stage gain".to_owned(),
            owner: None,
        },
    });
    assert!(pin_resp.ok);
    assert!(session.is_dirty());
    let save_res = session.save_to_disk().expect("save review pin");
    assert!(save_res.saved);
    assert!(!session.is_dirty());
    assert_eq!(
        session.check_external_disk_changes(),
        ExternalSyncAction::Suppressed
    );
}

#[test]
fn malformed_external_yaml_returns_read_error_without_corrupting_session() {
    let tmp = TempDir::new().expect("tempdir");
    let board_path = copy_u1_fixture_to(tmp.path());
    let mut session = DocumentSession::open(&board_path).expect("open session");
    let original_comp_count = session.circuit().components.len();

    // Simulate an external editor writing truncated/invalid YAML mid-save.
    fs::write(
        &session.store.paths().circuit_yaml,
        "components: [\n  broken: : :",
    )
    .expect("write malformed yaml");

    let action = session.check_external_disk_changes();
    assert!(matches!(action, ExternalSyncAction::ReadError(_)));
    assert_eq!(session.circuit().components.len(), original_comp_count);
    assert!(!session.is_dirty());
}

#[test]
fn watched_board_path_filter_and_hash_diff_cover_all_three_sibling_files() {
    let paths = CircuitPaths::from_path("/tmp/demo/env_follower.circuit.yaml");
    let dir = Path::new("/tmp/demo");

    assert!(event_touches_watched_circuit(
        &paths,
        dir,
        Path::new("/tmp/demo/env_follower.circuit.yaml")
    ));
    assert!(event_touches_watched_circuit(
        &paths,
        dir,
        Path::new("/tmp/demo/env_follower.symbols.kicad_sym")
    ));
    assert!(event_touches_watched_circuit(
        &paths,
        dir,
        Path::new("/tmp/demo/env_follower.layout.yaml")
    ));
    assert!(event_touches_watched_circuit(&paths, dir, dir));
    assert!(!event_touches_watched_circuit(
        &paths,
        dir,
        Path::new("/tmp/demo/env_follower.circuit.yaml.lock")
    ));
    assert!(!event_touches_watched_circuit(
        &paths,
        dir,
        Path::new("/tmp/demo/other_board.circuit.yaml")
    ));

    let h0 = CircuitFileHashes {
        circuit: Some(CircuitFileHashes::hash_bytes(b"c0")),
        symbols: Some(CircuitFileHashes::hash_bytes(b"s0")),
        layout: None,
    };
    let h1 = CircuitFileHashes {
        circuit: Some(CircuitFileHashes::hash_bytes(b"c1")),
        symbols: Some(CircuitFileHashes::hash_bytes(b"s0")),
        layout: Some(CircuitFileHashes::hash_bytes(b"l1")),
    };
    assert_eq!(
        h0.diff(&h1),
        vec![WatchedFileKind::Circuit, WatchedFileKind::Layout]
    );
}
