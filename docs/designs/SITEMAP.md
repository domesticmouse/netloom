# Design Documents Sitemap

Index of technical design documents in `docs/designs/`.

| Link | Date | Author | Components | Description |
| :--- | :--- | :--- | :--- | :--- |
| [netloom_gui_default_circuit_and_init.md](./netloom_gui_default_circuit_and_init.md) | 2026-12-19 | Brett Morgan | `netloom-gui`, `netloom-cli`, `netloom-core` | Align `netloom-gui` default circuit resolution (`main.circuit.yaml`) with zero-side-effect startup and add `netloom init`. |
| [issue48_pwr_flag_symbol_match.md](./issue48_pwr_flag_symbol_match.md) | 2026-12-19 | Brett Morgan | `netloom-core`, `netloom-cli` | Match KiCad 10 stock `power:PWR_FLAG` via lockfile-first resolution and fallback to eliminate `lib_symbol_mismatch` warnings. |
| [issue57_core_input_hardening.md](./issue57_core_input_hardening.md) | 2026-12-19 | Brett Morgan | `netloom-core` | Harden external-input boundaries across symbol parsing, persistence, export, and engine/IPC requests. |
| [issue58_gui_ipc_hardening.md](./issue58_gui_ipc_hardening.md) | 2026-12-19 | Brett Morgan | `netloom-gui` | Harden the local `AF_UNIX` NDJSON IPC server against client bugs, permission side effects, lifecycle leaks, and obscured bind errors. |
| [issue59_hud_launcher.md](./issue59_hud_launcher.md) | 2026-12-19 | Brett Morgan | `netloom-gui` | Replace macOS-only synchronous HUD subprocesses with a cross-platform, validated, off-UI-thread launcher for datasheets and URLs. |
| [issue60_cli_hardening.md](./issue60_cli_hardening.md) | 2026-12-19 | Brett Morgan | `netloom-cli`, `netloom-core`, `netloom-gui` | Fix Unicode/ragged table formatting, single-RTT `batch --save` IPC race, JLCPCB error envelopes, and CLI/MCP reliability gaps. |
| [issue61_gui_state_consistency.md](./issue61_gui_state_consistency.md) | 2026-12-19 | Brett Morgan | `netloom-gui` | Enforce derived-view synchronization and error-handling invariants across `CircuitProjection`, `SceneCache`, selection, ERC, and drawers. |
| [issue62_gui_drag_and_undo_hygiene.md](./issue62_gui_drag_and_undo_hygiene.md) | 2026-12-20 | Brett Morgan | `netloom-gui` | Eliminate drag hot-path heap allocations on the UI thread and bound undo memory retention. |
| [issue63_boundary_invariant_hardening.md](./issue63_boundary_invariant_hardening.md) | 2026-12-20 | Brett Morgan | `netloom-gui`, `netloom-core`, `netloom-cli` | Harden numerical and filesystem boundaries in `Camera`, `router.rs`, and `canonicalize_circuit_path`. |
| [issue64_core_api_ergonomics_and_hygiene.md](./issue64_core_api_ergonomics_and_hygiene.md) | 2026-12-20 | Brett Morgan | `netloom-core`, `netloom-cli`, `netloom-gui` | Improve internal `netloom-core` API ergonomics, error chains, and workspace lint hygiene. |
| [issue69_core_proptest_fuzzing.md](./issue69_core_proptest_fuzzing.md) | 2026-12-20 | Brett Morgan | `netloom-core` | Add stable-Rust `proptest` property-based tests and deep-nesting stress tests for external-input boundaries. |
| [issue70_partial_symbol_loading.md](./issue70_partial_symbol_loading.md) | 2026-12-20 | Brett Morgan | `netloom-core`, `netloom-cli` | Add opt-in `--skip-malformed` (`skip_malformed: bool`) partial loading for external `.kicad_sym` libraries with structured diagnostics. |
| [issue90_mcp_init_and_stale_server_detection.md](./issue90_mcp_init_and_stale_server_detection.md) | 2026-12-20 | Brett Morgan | `netloom-core`, `netloom-cli`, `netloom-gui`, `plugins/netloom` | Add MCP `init` (`adopt`), symmetric `symbol_refresh` auto-init, shared CLI/GUI/MCP build identity, and active stale-binary detection. |
