# Netloom Antigravity Plugin

Bundles the `netloom` stdio MCP server (`netloom mcp`) and the `netloom` collaborative circuit-capture skill for Antigravity (AGY).

## Prerequisites

Ensure the `netloom` CLI binary is installed on your `PATH`:

```bash
cargo install --path crates/netloom-cli
```

## Contents

- `plugin.json` — Antigravity plugin manifest.
- `mcp_config.json` & `.mcp.json` — Stdio MCP server registration for `netloom mcp` (all 13 dual-mode tools, zero hardcoded secrets, zero unpinned package runners).
- `assets/logo.svg` — Plugin icon asset.
- `skills/netloom/SKILL.md` — Collaborative AGY ↔ `netloom-gui` circuit-capture workflow.

## Validation

```bash
agy plugin validate --strict plugins/netloom
```
