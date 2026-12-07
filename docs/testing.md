# Testing

## Approach

- **Automated:** recognizer (trace fixtures), remap/scroll transforms, config parsing, protocol encode/decode round-trips. These run on any machine.
- **Manual, on hardware:** everything involving capture, emulation, clipboard and feel. Each PR lists exactly which checklist items were run, their results, and which were not run.
- Test only the affected surfaces per PR; run the full suite before merging phase branches.

Upstream's own rules still apply (see `AGENTS.md`): unit tests for utilities, integration tests for protocol behavior, and verify that `terminate()` releases keys on unexpected disconnect.

## Commands

GTK-free commands: see [reference/BUILD.md](reference/BUILD.md). Upstream CI (`.github/workflows/rust.yml`) runs `cargo fmt --check`, plus `cargo build`, `cargo check --workspace --all-targets --all-features`, `cargo test --workspace --all-features` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` on Linux, Windows and macOS with GTK installed.

Dev tools under `tools/` are separate crates (not root workspace members); check them from their own directory.

## Manual checklists

Per-phase checklists live in [planning/IMPLEMENTATION_PLAN.md](planning/IMPLEMENTATION_PLAN.md) under each phase's acceptance criteria. The Spike S1/S2 procedure is in `tools/gesture-probe/README.md`.
