# Netloom Antigravity Plugin

Bundles the `netloom` stdio MCP server (`netloom mcp`) and the `netloom` collaborative circuit-capture skill for Antigravity (AGY).

## Prerequisites

Ensure the `netloom` CLI binary is installed on your `PATH`:

```bash
cargo install --path crates/netloom-cli
```

## Installation (Project-Local)

Run `netloom agents install` from the root of any hardware project directory (or pass `--dir <PATH>`):

```bash
netloom agents install
```

This writes the 4 Antigravity-native plugin files (`plugin.json`, `mcp_config.json`, `assets/logo.svg`, and `skills/netloom/SKILL.md`) into `.agents/plugins/netloom/` so Antigravity loads `netloom mcp` only in that workspace. Re-running `netloom agents install` after upgrading `netloom` updates changed files in place.

## Contents

- `plugin.json` — Antigravity plugin manifest.
- `mcp_config.json` & `.mcp.json` — Stdio MCP server registration for `netloom mcp` (all 13 dual-mode tools, zero hardcoded secrets, zero unpinned package runners).
- `assets/logo.svg` — Plugin icon asset.
- `skills/netloom/SKILL.md` — Collaborative AGY ↔ `netloom-gui` circuit-capture workflow.

## Validation

```bash
agy plugin validate --strict plugins/netloom
```
