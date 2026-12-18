# Netloom

A native macOS circuit-capture desktop app (`netloom-gui` / `Netloom.app`), companion CLI (`netloom`), and bidirectional `rmcp` MCP server (`netloom mcp`) built on [`gpui-kit`](https://crates.io/crates/gpui-kit) for Antigravity (AGY)-driven schematic design and deterministic KiCad 10 handoff.

## Architecture & Origin

Netloom grew out of the architecture research and throwaway prototype evaluations in **[domesticmouse/gpui-kit-exploration](https://github.com/domesticmouse/gpui-kit-exploration)** (including the winning `proto/rts-schematic` prototype branch).

- **Circuit-to-Module Tutorial**: [`TUTORIAL.md`](TUTORIAL.md) — End-to-end walkthrough from a clean project and a circuit diagram to KiCad 10 handoff
- **Architecture Specification & Phased Plan**: [`docs/spec.md`](docs/spec.md)
- **Domain Glossary**: [`GLOSSARY.md`](GLOSSARY.md)
- **Architectural Decision Records**: [`docs/adr/`](docs/adr/)
- **Background Research**: [`docs/research/`](docs/research/)

## License

Licensed under the Apache License, Version 2.0. See [`LICENSE`](LICENSE) for details.

## Disclaimer

This is not an officially supported Google product.
