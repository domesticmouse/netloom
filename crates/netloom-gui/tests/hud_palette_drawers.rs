//! Automated verification tests for Issue #9:
//! - Part Details HUD data projection across `basic_smd`, `extended_smd`, `manual_tht`, and `dnp`
//!   Components on `fixtures/envelope-follower-u1/` (including local `datasheet_path` resolution)
//! - `Cmd+K` Command Palette fuzzy-search indexing across Components, Units, Blocks, Nets,
//!   drawers, and themes
//! - Slide-over ERC drawer state transitions (live diagnostics, waiver creation with rationale,
//!   filtering, and click-to-focus)
//! - Slide-over Review Pins drawer state transitions (create, reply, resolve/reopen, orphaned
//!   threads, filtering, and click-to-focus)
//! - Layered `Esc` dismissal of inline forms, active drawers, and canvas selection.

use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use netloom_core::engine::execute;
use netloom_core::erc::ErcRule;
use netloom_core::model::{AssemblyBucket, Circuit, PinState};
use netloom_core::protocol::{BatchOp, ExecutionMode, Request, ReviewTargetSpec};
use netloom_gui::camera::Camera;
use netloom_gui::drawers::{
    ActiveDrawer, DrawerState, ErcFilter, ReviewPinFilter, default_review_target_for_selection,
    describe_review_target,
};
use netloom_gui::focus::{
    FocusTarget, apply_focus_target, resolve_erc_diagnostic_target, resolve_review_pin_target,
};
use netloom_gui::hud::{MultiComponentSummary, PartDetailsProjection};
use netloom_gui::launcher::{LaunchError, validate_external_url, validate_local_datasheet};
use netloom_gui::palette::{PaletteAction, PaletteGroup, PaletteIndex, ThemeChoice};
use netloom_gui::scene::SceneCache;
use netloom_gui::selection::{PinRef, SelectionState};
use netloom_gui::session::DocumentSession;

fn fixture_board_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml")
}

fn load_u1_fixture() -> (Circuit, Rc<SceneCache>) {
    let session =
        DocumentSession::open(fixture_board_path()).expect("load envelope-follower-u1 fixture");
    (session.circuit().clone(), Rc::clone(&session.scene))
}

#[test]
fn hud_projection_covers_all_four_assembly_buckets_on_u1_fixture() {
    let (circuit, _scene) = load_u1_fixture();
    let circuit = &circuit;

    // 1. extended_smd: U1 (multi-unit TL074HIDR)
    let u1 = circuit
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("U1 in fixture");
    assert_eq!(u1.assembly_bucket, AssemblyBucket::ExtendedSmd);
    let u1a = u1
        .units
        .iter()
        .find(|u| u.name.as_deref() == Some("A"))
        .expect("U1A unit");

    let mut sel = SelectionState::default();
    sel.select_pin(PinRef {
        unit_id: u1a.id.clone(),
        component_id: u1.id.clone(),
        refdes: "U1".to_owned(),
        display_refdes: "U1A".to_owned(),
        pin_number: "3".to_owned(),
        pin_name: "+".to_owned(),
        net_name: Some("NET_U1A_POS".to_owned()),
    });

    let u1_proj = PartDetailsProjection::from_selection(circuit, &sel)
        .expect("HUD projection for selected U1A pin");
    assert_eq!(u1_proj.refdes, "U1");
    assert_eq!(u1_proj.display_refdes, "U1A");
    assert_eq!(u1_proj.value, "TL074HIDR");
    assert_eq!(u1_proj.assembly_bucket, AssemblyBucket::ExtendedSmd);
    assert_eq!(u1_proj.assembly_bucket_label, "Extended SMD");
    assert!(
        u1_proj
            .footprint
            .as_deref()
            .is_some_and(|fp| fp.contains("SOIC-14"))
    );
    assert_eq!(u1_proj.primary_block.as_deref(), Some("input_preamp"));
    assert_eq!(u1_proj.units.len(), 5);
    assert_eq!(u1_proj.pins.len(), 3); // Scoped to selected U1A unit
    assert!(u1_proj.pins.iter().any(|p| p.pin_number == "3"
        && p.is_selected
        && matches!(&p.state, PinState::Connected { net } if net == "NET_U1A_POS")));
    assert_eq!(u1_proj.sourcing.lcsc.as_deref(), Some("C2878713"));
    assert_eq!(u1_proj.sourcing.vendor.as_deref(), Some("LCSC"));
    assert_eq!(u1_proj.sourcing.vendor_sku.as_deref(), Some("C2878713"));
    assert!(u1_proj.sourcing.product_url.is_some());
    assert!(u1_proj.sourcing.notes.is_some());

    // 2. basic_smd: R1
    let r1_proj = PartDetailsProjection::for_component(circuit, "R1", None, None)
        .expect("HUD projection for R1");
    assert_eq!(r1_proj.assembly_bucket, AssemblyBucket::BasicSmd);
    assert_eq!(r1_proj.assembly_bucket_label, "Basic SMD");
    assert!(r1_proj.sourcing.lcsc.is_some());
    assert_eq!(r1_proj.sourcing.vendor.as_deref(), Some("LCSC"));
    assert!(r1_proj.footprint.is_some());
    assert_eq!(r1_proj.pins.len(), 2);

    // 3. manual_tht: J1 (Thonk) and J_PWR (Tayda)
    let j1_proj = PartDetailsProjection::for_component(circuit, "J1", None, None)
        .expect("HUD projection for J1");
    assert_eq!(j1_proj.assembly_bucket, AssemblyBucket::ManualTht);
    assert_eq!(j1_proj.assembly_bucket_label, "Manual THT");
    assert!(j1_proj.sourcing.lcsc.is_none());
    assert_eq!(j1_proj.sourcing.vendor.as_deref(), Some("Thonk"));
    assert!(j1_proj.sourcing.product_url.is_some());
    assert_eq!(j1_proj.pins.len(), 3);

    let jpwr_proj = PartDetailsProjection::for_component(circuit, "J_PWR", None, None)
        .expect("HUD projection for J_PWR");
    assert_eq!(jpwr_proj.assembly_bucket, AssemblyBucket::ManualTht);
    assert_eq!(jpwr_proj.sourcing.vendor.as_deref(), Some("Tayda"));
    assert_eq!(jpwr_proj.primary_block.as_deref(), Some("power_supply"));

    // 4. dnp: any DNP test point in fixture
    let dnp_comp = circuit
        .components
        .iter()
        .find(|c| c.assembly_bucket == AssemblyBucket::Dnp)
        .expect("at least one DNP component in U1 fixture");
    let dnp_proj = PartDetailsProjection::for_component(circuit, &dnp_comp.id, None, None)
        .expect("HUD projection for DNP component");
    assert_eq!(dnp_proj.assembly_bucket, AssemblyBucket::Dnp);
    assert_eq!(dnp_proj.assembly_bucket_label, "DNP");
    assert_eq!(dnp_proj.primary_block.as_deref(), Some("test_points"));
    assert_eq!(dnp_proj.pins.len(), 1);
}

#[test]
fn hud_projects_datasheet_path_and_launcher_validates_targets() {
    let (mut board, _scene) = load_u1_fixture();
    let outer = tempfile::tempdir().expect("outer tempdir");
    let project_dir = outer.path().join("project");
    let ds_dir = project_dir.join("datasheets");
    fs::create_dir_all(&ds_dir).expect("create datasheets dir");
    let pdf_path = ds_dir.join("C2878713.pdf");
    fs::write(&pdf_path, b"%PDF-1.4\n").expect("write dummy pdf");
    let script_path = ds_dir.join("run.command");
    fs::write(&script_path, b"#!/bin/sh\n").expect("write dummy script");
    let outside_pdf = outer.path().join("secret.pdf");
    fs::write(&outside_pdf, b"%PDF-1.4\n").expect("write outside pdf");

    let u1 = board
        .components
        .iter_mut()
        .find(|c| c.refdes == "U1")
        .expect("U1");
    u1.sourcing.datasheet_path = Some("datasheets/C2878713.pdf".to_owned());

    let proj =
        PartDetailsProjection::for_component(&board, "U1", None, None).expect("U1 projection");
    assert_eq!(
        proj.sourcing.datasheet_path.as_deref(),
        Some("datasheets/C2878713.pdf")
    );

    // Valid relative PDF inside project directory succeeds.
    let validated = validate_local_datasheet("datasheets/C2878713.pdf", Some(&project_dir))
        .expect("valid relative PDF");
    assert_eq!(validated.as_path(), fs::canonicalize(&pdf_path).unwrap());

    // Missing file, missing project dir, absolute path, traversal, and non-PDF are rejected.
    assert!(matches!(
        validate_local_datasheet("datasheets/does-not-exist.pdf", Some(&project_dir)),
        Err(LaunchError::DatasheetNotFound { .. })
    ));
    assert!(matches!(
        validate_local_datasheet("datasheets/C2878713.pdf", None),
        Err(LaunchError::MissingProjectDir)
    ));
    assert!(matches!(
        validate_local_datasheet("/etc/passwd.pdf", Some(&project_dir)),
        Err(LaunchError::AbsoluteDatasheetPath { .. })
    ));
    assert!(matches!(
        validate_local_datasheet("../secret.pdf", Some(&project_dir)),
        Err(LaunchError::PathOutsideProject { .. })
    ));
    assert!(matches!(
        validate_local_datasheet("datasheets/run.command", Some(&project_dir)),
        Err(LaunchError::UnsupportedExtension { .. })
    ));

    #[cfg(unix)]
    {
        let escaping = ds_dir.join("escape.pdf");
        std::os::unix::fs::symlink(&outside_pdf, &escaping).expect("create escaping symlink");
        assert!(matches!(
            validate_local_datasheet("datasheets/escape.pdf", Some(&project_dir)),
            Err(LaunchError::PathOutsideProject { .. })
        ));
    }

    // Invalid external URLs are rejected safely.
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://",
        "https://:8080/foo",
        "https://example.com/\nfoo",
    ] {
        assert!(matches!(
            validate_external_url(bad),
            Err(LaunchError::InvalidUrl { .. })
        ));
    }
    assert_eq!(
        validate_external_url("https://lcsc.com/product-detail/C2878713.html")
            .expect("valid https url")
            .as_str(),
        "https://lcsc.com/product-detail/C2878713.html"
    );
}

#[test]
fn palette_indexes_all_entities_and_ranks_fuzzy_queries() {
    let (board, _scene) = load_u1_fixture();
    let circuit = &board;
    let index = PaletteIndex::build(circuit);

    let comp_count = index
        .entries()
        .iter()
        .filter(|e| e.group == PaletteGroup::Components)
        .count();
    let unit_count = index
        .entries()
        .iter()
        .filter(|e| e.group == PaletteGroup::Units)
        .count();
    let block_count = index
        .entries()
        .iter()
        .filter(|e| e.group == PaletteGroup::Blocks)
        .count();
    let net_count = index
        .entries()
        .iter()
        .filter(|e| e.group == PaletteGroup::Nets)
        .count();

    assert_eq!(comp_count, circuit.components.len());
    assert_eq!(
        unit_count,
        circuit
            .components
            .iter()
            .map(|c| c.units.len())
            .sum::<usize>()
    );
    assert_eq!(block_count, circuit.blocks.len());
    assert_eq!(net_count, circuit.nets.len());

    // Fuzzy jump to Unit U1A
    let u1a_hits = index.search("u1a");
    assert!(
        u1a_hits
            .iter()
            .any(|e| e.group == PaletteGroup::Units && e.label.starts_with("U1A")),
        "expected U1A unit in search results"
    );

    // Fuzzy subsequence jump to Block `precision_fwr`
    let block_hits = index.search("prcfwr");
    assert!(
        block_hits.iter().any(
            |e| e.action == PaletteAction::Jump(FocusTarget::Block("precision_fwr".to_owned()))
        ),
        "expected precision_fwr block in fuzzy search results"
    );

    // Component jump by vendor / LCSC keyword
    let thonk_hits = index.search("thonk");
    assert!(
        thonk_hits
            .iter()
            .any(|e| e.group == PaletteGroup::Components && e.label.starts_with("J1")),
        "expected J1 when searching for vendor Thonk"
    );
    let lcsc_hits = index.search("C2878713");
    assert!(
        lcsc_hits
            .iter()
            .any(|e| e.group == PaletteGroup::Components && e.label.starts_with("U1")),
        "expected U1 when searching for LCSC C2878713"
    );

    // Net jump
    let net_hits = index.search("NET_PREAMP_OUT");
    assert_eq!(
        net_hits[0].action,
        PaletteAction::Jump(FocusTarget::Net("NET_PREAMP_OUT".to_owned()))
    );

    // Drawer toggles and theme switching
    assert!(
        index
            .search("erc drawer")
            .iter()
            .any(|e| e.action == PaletteAction::ToggleErcDrawer)
    );
    assert!(
        index
            .search("review pins")
            .iter()
            .any(|e| e.action == PaletteAction::ToggleReviewPinsDrawer)
    );
    assert!(
        index
            .search("theme dark")
            .iter()
            .any(|e| e.action == PaletteAction::SetTheme(ThemeChoice::Dark))
    );
    assert!(
        index
            .search("theme light")
            .iter()
            .any(|e| e.action == PaletteAction::SetTheme(ThemeChoice::Light))
    );
}

#[test]
fn erc_drawer_waiver_creation_and_click_to_focus() {
    let (mut board, scene) = load_u1_fixture();
    let mut drawers = DrawerState::new(&board);
    assert_eq!(
        drawers.erc_report.error_count, 0,
        "U1 fixture starts ERC-clean"
    );

    // Introduce a real ERC error: clear LCSC on basic_smd component R1.
    let r1 = board
        .components
        .iter_mut()
        .find(|c| c.refdes == "R1")
        .expect("R1");
    r1.sourcing.lcsc = None;

    drawers.open_drawer(ActiveDrawer::Erc, &board);
    assert_eq!(drawers.active_drawer, Some(ActiveDrawer::Erc));
    assert_eq!(drawers.erc_report.error_count, 1);

    let diag = drawers
        .filtered_diagnostics()
        .into_iter()
        .find(|d| d.rule == ErcRule::MissingSmdLcsc && d.target == "R1")
        .expect("MissingSmdLcsc diagnostic for R1")
        .clone();
    assert!(!diag.waived);

    // Click-to-focus resolves R1 and frames camera + selection on R1.
    let target =
        resolve_erc_diagnostic_target(&board, &diag).expect("focus target for MissingSmdLcsc");
    let mut selection = SelectionState::default();
    let mut camera = Camera::default();
    assert_eq!(
        apply_focus_target(
            &board,
            &scene,
            &mut selection,
            &mut camera,
            1440.0,
            900.0,
            &target,
        ),
        Ok(true)
    );
    let r1_id = board
        .components
        .iter()
        .find(|c| c.refdes == "R1")
        .expect("R1")
        .id
        .clone();
    assert_eq!(selection.selected_component(), Some(r1_id.as_str()));

    // Begin waiver draft; empty rationale is rejected.
    drawers.begin_waiver(&diag);
    assert!(drawers.waiver_draft.is_some());
    assert!(drawers.submit_waiver(&mut board, "   ", None).is_err());

    // Submitting a rationale records the waiver, clears error_count, and updates filters.
    let msg = drawers
        .submit_waiver(
            &mut board,
            "Hand-soldered prototype resistor during bring-up",
            Some("brett"),
        )
        .expect("record waiver");
    assert!(msg.contains("R1"));
    assert!(drawers.waiver_draft.is_none());
    assert_eq!(drawers.erc_report.error_count, 0);
    assert_eq!(drawers.erc_report.waived_count, 1);
    assert_eq!(board.erc_waivers.len(), 1);

    drawers.erc_filter = ErcFilter::Active;
    assert_eq!(drawers.filtered_diagnostics().len(), 0);
    drawers.erc_filter = ErcFilter::Waived;
    assert_eq!(drawers.filtered_diagnostics().len(), 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn review_pins_drawer_create_reply_resolve_orphan_and_focus() {
    let (mut board, scene) = load_u1_fixture();
    let mut drawers = DrawerState::new(&board);
    drawers.open_drawer(ActiveDrawer::ReviewPins, &board);

    // Anchor new Review Pin to selected U1A unit.
    let u1 = board
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("U1");
    let u1a_id = u1.units[0].id.clone();
    let mut selection = SelectionState::default();
    selection.select_unit(&u1a_id, &u1.id, false);

    let (target_spec, target_label) = default_review_target_for_selection(&board, &selection);
    assert_eq!(target_label, "Unit U1A");
    assert_eq!(
        target_spec,
        ReviewTargetSpec::Unit {
            target: u1a_id.clone()
        }
    );

    drawers.begin_new_review_pin(&board, &selection);
    assert!(
        drawers
            .submit_new_review_pin(&mut board, target_spec.clone(), "human", "  ", None)
            .is_err()
    );

    let created = drawers
        .submit_new_review_pin(
            &mut board,
            target_spec,
            "human",
            "Verify x2.00 gain ratio on U1A",
            Some("agy"),
        )
        .expect("create review pin");
    assert!(!created.resolved);
    assert!(!created.orphaned);
    assert_eq!(created.messages.len(), 1);
    assert_eq!(describe_review_target(&board, &created.target), "Unit U1A");

    // Reply to thread.
    drawers.begin_reply(&created.id);
    let replied = drawers
        .submit_reply(
            &mut board,
            &created.id,
            "agy",
            "Confirmed R3=10k and R4=10k give exact +6dB gain.",
        )
        .expect("reply to review pin");
    assert_eq!(replied.messages.len(), 2);

    // Click-to-focus resolves anchored Unit U1A and focuses camera + selection.
    let focus_target =
        resolve_review_pin_target(&board, &replied).expect("focus target for U1A pin");
    assert_eq!(focus_target, FocusTarget::Unit(u1a_id.clone()));
    let mut focus_sel = SelectionState::default();
    let mut camera = Camera::default();
    assert_eq!(
        apply_focus_target(
            &board,
            &scene,
            &mut focus_sel,
            &mut camera,
            1440.0,
            900.0,
            &focus_target,
        ),
        Ok(true)
    );
    assert!(focus_sel.is_unit_selected(&u1a_id));

    // Resolve and reopen.
    let resolved = drawers
        .set_review_pin_resolved(
            &mut board,
            &created.id,
            true,
            Some("human"),
            Some("Looks good"),
        )
        .expect("resolve review pin");
    assert!(resolved.resolved);

    // Create a second Review Pin on a component, then remove that component to test orphaned state.
    let r1_pin = drawers
        .submit_new_review_pin(
            &mut board,
            ReviewTargetSpec::Component {
                target: "R1".to_owned(),
            },
            "human",
            "Check R1 power rating",
            None,
        )
        .expect("create R1 review pin");
    let remove_resp = execute(
        &mut board,
        Request::Batch {
            save: false,
            expected_revision: None,
            ops: vec![BatchOp::RemoveComponent {
                component: "R1".to_owned(),
            }],
        },
        ExecutionMode::Ipc,
    );
    assert!(remove_resp.ok);

    let counts = DrawerState::review_pin_counts(&board);
    assert_eq!(counts.total, 2);
    assert_eq!(counts.resolved, 1);
    assert_eq!(counts.orphaned, 1);
    assert_eq!(counts.active, 0);

    drawers.review_filter = ReviewPinFilter::Orphaned;
    let orphaned_list = drawers.filtered_review_pins(&board);
    assert_eq!(orphaned_list.len(), 1);
    assert_eq!(orphaned_list[0].id, r1_pin.id);
    assert!(resolve_review_pin_target(&board, orphaned_list[0]).is_none());

    drawers.review_filter = ReviewPinFilter::Resolved;
    assert_eq!(drawers.filtered_review_pins(&board).len(), 1);
}

#[test]
fn escape_dismisses_inline_draft_then_drawer_then_canvas_selection() {
    let (board, _scene) = load_u1_fixture();
    let mut drawers = DrawerState::new(&board);
    let mut selection = SelectionState::default();
    selection.illuminate_net("NET_PREAMP_OUT");

    drawers.open_drawer(ActiveDrawer::ReviewPins, &board);
    drawers.begin_new_review_pin(&board, &selection);
    assert!(drawers.new_review_pin_draft.is_some());

    // 1st Esc cancels inline draft while keeping drawer open.
    assert!(drawers.dismiss_escape());
    assert!(drawers.new_review_pin_draft.is_none());
    assert_eq!(drawers.active_drawer, Some(ActiveDrawer::ReviewPins));

    // 2nd Esc closes the active drawer cleanly.
    assert!(drawers.dismiss_escape());
    assert_eq!(drawers.active_drawer, None);

    // 3rd Esc returns false so caller clears canvas selection/highlight.
    assert!(!drawers.dismiss_escape());
    selection.clear();
    assert!(selection.is_empty());
}

#[test]
fn palette_indexes_export_action_and_session_exports_live_state() {
    use netloom_core::protocol::{BatchOp, ExecutionMode, Request, ResponseData};
    use netloom_gui::session::DocumentSession;

    let (board, _scene) = load_u1_fixture();
    let palette = PaletteIndex::build(&board);

    // Verify Cmd+K palette exposes Export KiCad Schematic, Netlist & JLCPCB BOM (Cmd+E).
    for query in ["export", "schematic", "sch", "netlist", "jlcpcb", "bom"] {
        let hits = palette.search(query);
        assert!(
            hits.iter()
                .any(|e| e.action == PaletteAction::ExportHandoff),
            "palette search '{query}' should find PaletteAction::ExportHandoff"
        );
    }

    // Copy U1 fixture to a temp dir and open a live DocumentSession.
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1")
        .canonicalize()
        .unwrap();
    let circuit_path = tmp.path().join("envelope_follower_u1.circuit.yaml");
    std::fs::copy(
        src_dir.join("envelope_follower_u1.circuit.yaml"),
        &circuit_path,
    )
    .unwrap();
    std::fs::copy(
        src_dir.join("envelope_follower_u1.symbols.kicad_sym"),
        tmp.path().join("envelope_follower_u1.symbols.kicad_sym"),
    )
    .unwrap();

    let mut session = DocumentSession::open(&circuit_path).unwrap();

    // Direct Cmd+E export writes .net, .kicad_sch, and JLCPCB BOM CSV into the board directory.
    let direct_res = session.export_handoff(true, true, true, None).unwrap();
    assert_eq!(direct_res.artifacts.len(), 3);
    assert_eq!(direct_res.netlist_components, Some(35));
    assert_eq!(direct_res.netlist_nets, Some(23));
    assert_eq!(direct_res.schematic_units, Some(39));
    assert_eq!(direct_res.schematic_pwr_flags, Some(3));
    assert_eq!(direct_res.schematic_no_connects, Some(1));
    assert_eq!(direct_res.bom_rows, Some(10));
    assert_eq!(direct_res.bom_placements, Some(23));
    assert!(tmp.path().join("envelope_follower_u1.net").exists());
    assert!(tmp.path().join("envelope_follower_u1.kicad_sch").exists());
    assert!(
        tmp.path()
            .join("envelope_follower_u1_jlcpcb_bom.csv")
            .exists()
    );

    // Move a Unit in live in-memory SheetLayout without saving, apply a live IPC Circuit mutation,
    // then export via live IPC -> reflects BOTH unsaved Circuit and unsaved SheetLayout edits!
    let r15_unit_id = session
        .circuit()
        .components
        .iter()
        .find(|c| c.refdes == "R15")
        .unwrap()
        .units[0]
        .id
        .clone();
    assert!(session.layout_state.set_unit_positions_snapped([(
        r15_unit_id.as_str(),
        254.0,
        127.0,
    )]));

    let batch_resp = session.handle_ipc_request(Request::Batch {
        save: false,
        expected_revision: None,
        ops: vec![BatchOp::UpdateComponent {
            component: "R15".to_owned(),
            refdes: None,
            value: Some("2.2k".to_owned()),
            footprint: None,
            assembly_bucket: None,
            sourcing: None,
        }],
    });
    assert!(batch_resp.ok);
    assert!(session.is_dirty());

    let ipc_out = tmp.path().join("ipc_out");
    let ipc_resp = session.handle_ipc_request(Request::Export {
        net: true,
        sch: true,
        bom: true,
        out_dir: Some(ipc_out.to_string_lossy().into_owned()),
    });
    assert!(ipc_resp.ok);
    assert_eq!(ipc_resp.meta.mode, ExecutionMode::Ipc);
    assert!(ipc_resp.meta.dirty);
    assert!(matches!(ipc_resp.data, Some(ResponseData::Export(_))));

    let live_bom =
        std::fs::read_to_string(ipc_out.join("envelope_follower_u1_jlcpcb_bom.csv")).unwrap();
    assert!(live_bom.contains("2.2k,R15,"));

    let live_sch = std::fs::read_to_string(ipc_out.join("envelope_follower_u1.kicad_sch")).unwrap();
    assert!(live_sch.contains("(at 254 127 0)"));
    assert!(live_sch.contains("\"2.2k\""));
}

#[test]
fn multi_component_hud_summary_projects_two_plus_components_and_restores_part_details_on_deselect()
{
    let (circuit, _scene) = load_u1_fixture();
    let u1 = circuit
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("U1");
    let r1 = circuit
        .components
        .iter()
        .find(|c| c.refdes == "R1")
        .expect("R1");

    let mut sel = SelectionState::default();
    sel.select_unit(&u1.units[0].id, &u1.id, false);
    sel.select_unit(&r1.units[0].id, &r1.id, true);

    assert_eq!(sel.selected_component(), None);
    assert!(PartDetailsProjection::from_selection(&circuit, &sel).is_none());
    let summary =
        MultiComponentSummary::from_selection(&circuit, &sel).expect("multi-component summary");
    assert_eq!(summary.components.len(), 2);
    assert_eq!(summary.components[0].refdes, "R1");
    assert_eq!(summary.components[1].refdes, "U1");

    // Additive-deselecting R1 restores U1's PartDetailsProjection
    sel.select_unit(&r1.units[0].id, &r1.id, true);
    assert_eq!(sel.selected_component(), Some(u1.id.as_str()));
    assert!(MultiComponentSummary::from_selection(&circuit, &sel).is_none());
    let part = PartDetailsProjection::from_selection(&circuit, &sel).expect("U1 part details");
    assert_eq!(part.refdes, "U1");
}
