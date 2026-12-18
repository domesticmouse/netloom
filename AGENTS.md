## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues (`domesticmouse/netloom`) via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five-label triage vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at the repo root). See `docs/agents/domain.md`.

### Testing & IPC

Mutation-testing patterns (`cargo-mutants` PR diff), `!Send` GUI session / `AF_UNIX` IPC test harnesses, and incremental wire re-routing invariants. See `docs/agents/testing-and-ipc.md`.
