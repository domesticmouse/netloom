# Typed Core Command Surface with BAML-Style Agent CLI Views and Non-Destructive Live IPC

We expose one strongly typed `Request`/`Response` command surface (`serde` + `schemars`) in `netloom-core` ([`crates/netloom-core/src/protocol.rs`](../../crates/netloom-core/src/protocol.rs)) for both Live GUI (`AF_UNIX` NDJSON IPC) and Headless Mode, while layering BAML-style token-efficient CLI views (`describe [--search]`, read-only `query <SQL>`, `check` with `--diagnostic-format`, `--output-preset auto|human|agent`, and `--output-format text|json|jsonl`), atomic `batch` mutations with `expected_revision` optimistic concurrency, dual UUID-or-name addressing, and non-destructive Live IPC undo semantics.

## Considered Options

- **Raw `--json`-only CLI**: Forces AGY to ingest verbose JSON envelopes for routine discovery and diagnostics, inflating token burn.
- **Single-action commands with UUID-only addressing**: Requires 100+ round-trips and prior UUID lookups to construct a 35-part circuit or refactor a **Block**.
- **Auto-saving every Live IPC mutation to disk**: Keeps disk perpetually synced, but silently forces unrelated unsaved GUI edits to disk and makes agent edits harder to review before saving.

## Consequences

- `netloom-core` remains 1:1 adaptable to `netloom mcp` (`rmcp`, [`crates/netloom-cli/src/mcp.rs`](../../crates/netloom-cli/src/mcp.rs)) with zero domain-model churn, while AGY gets low-token progressive discovery (`describe --search`), ad-hoc SQL queries (`query`), and concise **ERC** diagnostics (`check`) in CLI mode.
- Live IPC mutations apply in-memory as a single undoable step (`Cmd+Z`), trigger `cx.notify()`, and mark the document dirty (persisted via `Cmd+S`, `save`, or CLI `--save`), whereas Headless Mode always saves atomically to disk on mutation.
