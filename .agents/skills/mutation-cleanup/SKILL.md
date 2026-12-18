---
name: mutation-cleanup
description: Run a focused cargo-mutants cleanup pass on one or more Rust crates/files, add unit tests to kill surviving mutants, verify with clippy/nextest/llvm-cov, and open a PR. Use when asked for a mutation cleanup pass, to improve mutation kill rate, or to close cargo-mutants gaps.
---

# Mutation Cleanup Pass

Repeatable workflow for raising `cargo-mutants` kill rates in small, verifiable batches.

## Context Pointers

- Exclusion globs & regexes: `.cargo/mutants.toml`
- Repo mutation/IPC testing gotchas: `docs/agents/testing-and-ipc.md`
- PR body format: use the `pr` skill

## Steps

### 1. Sync & isolate
- Fetch `origin/main` and inspect `git status --short`.
- Work on a clean branch off `main` (e.g., `test/<crate>-mutation-coverage`). If the active checkout has unrelated uncommitted work, keep it untouched and apply only the touched test files onto a temporary `git worktree` off `main` when committing/pushing.

### 2. Baseline a small batch (1–3 files in one crate)
Run `cargo-mutants` scoped to the target files:

```bash
cargo mutants -p <crate> -f <file1> [-f <file2>] \
  --test-tool=nextest -j 4 --all-features --cargo-arg=--locked
```

- **Sandbox gotcha:** Tests that bind loopback TCP sockets (`netloom-cli::parts_cli`) or `AF_UNIX` sockets fail with `Operation not permitted` in the default sandbox; run those crates with `BypassSandbox: true`.
- **Done when:** Every `MISSED` entry in `mutants.out/missed.txt` for the batch is read against its source lines.

### 3. Kill non-equivalent mutants
- Add focused `#[cfg(test)] mod tests` unit tests directly in the target modules (prefer test-only changes; keep production code untouched unless a dead/redundant guard is clearly worth simplifying).
- Assert exact values, boundary operators (`<` vs `<=`, `>` vs `>=`), error vs `NotFound` arms, default serde values, and non-matching filter cases so every operator/guard mutation goes red.
- Explicitly classify mathematically equivalent mutants (e.g., `Path::new("").join(x)` vs `PathBuf::from(x)`, or a `default_*` returning a `const` already equal to `1`) and leave them unmutated with a brief note.
- **Done when:** Every non-equivalent mutant in the batch has a dedicated test assertion.

### 4. Verify & re-mutate
Run all gates in order:

```bash
cargo fmt -p <crate> -- --check
cargo clippy -p <crate> --all-targets --all-features --locked -- -D warnings
cargo nextest run -p <crate> --all-features --locked
cargo mutants -p <crate> -f <file1> [-f <file2>] \
  --test-tool=nextest -j 4 --all-features --cargo-arg=--locked
cargo llvm-cov nextest -p <crate> --all-features --locked
```

- **Done when:** `fmt`, `clippy -D warnings`, and `nextest` pass with zero warnings, and `cargo mutants` confirms all non-equivalent mutants in the batch are caught (or timed out).

### 5. Report & PR
- Summarize before/after kill rate, missed counts, equivalent mutants, and line coverage in a compact per-file table.
- Keep one PR per crate (or logical batch) off `main`, formatted with the `pr` skill template.
