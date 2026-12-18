# netloom-cli

## Overview

The `netloom-cli` crate packages the `netloom` binary (`Cargo.toml`), providing the CLI frontend, dual-mode `AF_UNIX` IPC / headless disk dispatcher, stdio MCP server (`rmcp`), JLCPCB/LCSC parts catalog & datasheet client, and `text`/`json`/`jsonl` response formatters over `netloom-core`. Integration test suites under `tests/` are excluded from this contract index; verify the crate with `cargo test -p netloom-cli`.

## Subdirectories & Boundaries

- `src`: [./src/README.md](./src/README.md) - `netloom` binary entrypoint, `clap` CLI definitions, dual-mode IPC/headless dispatcher, 13-tool stdio MCP server (`NetloomMcpServer`), synchronous JLCPCB/jlcsearch parts & PDF datasheet client (`PartsClient`), and `Human`/`Agent` response formatters (`format_response`).
