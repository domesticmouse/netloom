# Split-Binary Architecture: Local CLI Server + GPUI Kit WASM Frontend

> **Historical research note:** Exploratory post-v1 research carried over from `gpui-kit-exploration`. See [`docs/spec.md`](../spec.md) and [`docs/adr/`](../adr/) for the implemented Netloom architecture.

**Status:** Area for further exploration (validated via spikes on `proto/wasm-dual-pane-ide` and `proto/wasm-rts-schematic`)  
**Date:** 2026-12-18

## Concept

Instead of shipping a native desktop GUI binary alongside a CLI that communicates over `AF_UNIX`, ship a **split-binary** (or single CLI binary with an embedded browser bundle):

- **Local CLI server (native Rust):** Owns filesystem persistence (`*.circuit.yaml`, `.symbols.yaml`, `.layout.yaml`), local KiCad symbol/footprint library access, ERC/netlist/SKiDL handoff, and agent/CLI command execution.
- **Browser frontend (`gpui-kit 1.0.0` compiled to `wasm32-unknown-unknown`):** The exact same `gpui-kit` Rust UI code compiled directly to WASM via `gpui_platform_web` + `gpui_renderer_wgpu` (WebGPU / WebGL2), served over `localhost` by the CLI server.

## What Was Validated

Both **Prototype A** (`proto/wasm-dual-pane-ide`) and **Prototype D** (`proto/wasm-rts-schematic`) were compiled directly from their existing `gpui-kit 1.0.0` (`gpui = "=0.3.0"`) UI code to `wasm32-unknown-unknown` and verified in Chrome over WebGPU:

- **Native GPUI rendering in the browser:** `gpui_platform_web::WebPlatform` (`single_threaded_web()`) initializes `BrowserWebGpu`, auto-mounts its `<canvas>`, and tracks `window.devicePixelRatio` / `devicePixelContentBoxSize` for crisp HiDPI / Retina rendering.
- **Minimal source delta from desktop:** Only desktop-only infrastructure (`AF_UNIX` IPC, `tempfile`/disk I/O, `std::time::Instant::now()`, desktop `WindowBounds`/`cx.quit()`) needed `#[cfg(not(target_family = "wasm"))]` gating; all GPUI views, `EditorState` + LSP, custom `canvas` rendering, A* wire routing, and KiCad `.kicad_sym` parsing compiled and ran unchanged.
- **Measured bundle sizes (default `--release`, before `lto` / `opt-level = "z"` / `wasm-opt`):**

| Prototype | Raw `.wasm` (`--dev`) | Raw `.wasm` (`--release`) | `gzip -9` | `brotli -q 6` | JS glue |
| :--- | ---: | ---: | ---: | ---: | ---: |
| **Prototype A** (`proto/wasm-dual-pane-ide`) | 90.0 MB | 28.1 MB | 7.7 MB | 5.6 MB | 168 KB |
| **Prototype D** (`proto/wasm-rts-schematic`) | 90.0 MB | 27.8 MB | 7.6 MB | 5.6 MB | 168 KB |

- **KiCad symbol transfer footprint:** The 13 KiCad 10 symbols (including `TL074` → `LM2902` inheritance) used by `envelope_follower_u1` total only **41 KB** uncompressed across 7 `.kicad_sym` snippets — trivial for a local CLI server to stream to the browser on demand.

## Key Technical Findings & Sharp Edges

1. **Single-threaded WASM on stable Rust:** `gpui-kit`'s default `web-threads` feature requires nightly `-Z build-std` and `SharedArrayBuffer` (`COOP`/`COEP`). Disabling default features on `wasm` (`features = ["gpui-pre", "component", "assets"]`) and booting with `gpui_kit::platform::single_threaded_web()` compiles cleanly on stable Rust.
2. **Fonts must be bundled or fetched:** WASM has no OS font directory; omitting `cx.text_system().add_fonts(...)` panics on first layout (`failed to resolve font '.SystemUIFont'`). `Theme::global_mut(cx)` font overrides must be applied *after* `Theme::change(...)`.
3. **Icons on WASM:** `gpui_kit::assets::Assets::default()` uses an empty endpoint (`""`), which causes `reqwest::get("/assets/icons/...")` to fail on relative URLs. Pass `window.location.origin` to `Assets::new(...)` (and serve `/assets/icons/*.svg`) or statically embed used icons via `gpui_kit::assets::icon_assets!`.
4. **Schematic symbol detail spotted during testing:** KiCad op-amp `+` / `-` markers are pin names (`(name "+")`, `(name "-")`), not polylines; `canvas_view.rs` currently paints pin numbers only (affects both desktop and WASM).

## Areas for Further Exploration

- **Transport & live sync:** Replace `AF_UNIX` NDJSON IPC with a localhost HTTP + WebSocket bridge (same `circuit-core` `Request`/`Response` protocol) so CLI/agent mutations stream live to the open browser tab and UI edits persist back to disk.
- **Single-binary packaging & size optimization:** Measure `lto = true`, `opt-level = "z"`, `codegen-units = 1`, `strip = true`, and `wasm-opt -Oz`, and evaluate embedding the brotli-compressed `.wasm`, open-source fonts (e.g., Inter + DejaVu Sans Mono / JetBrains Mono), and `icon_assets!` inside the CLI server binary.
- **Browser UX & ergonomics:** Evaluate browser-reserved shortcuts (`Cmd+W`, `Cmd+Q`, `Cmd+K`, `Cmd+S`), clipboard/IME behavior in `EditorState`, WebGL2 fallback on browsers without WebGPU, and multi-tab locking/reconnection semantics.
- **Symbol & asset pipeline:** Have the CLI server resolve and serve referenced `.kicad_sym` definitions from the user's local KiCad installation (with an optional offline fallback bundle).
