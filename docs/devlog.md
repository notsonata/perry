# Devlog

## 2026-12-07: Phase 0 setup, GTK-free build, upstream survey, gesture probe

Cloned upstream lan-mouse at `69958c6` (remote `upstream`), split the plan into `docs/planning/`, and started Phase 0.

- **Changes**:
  - `docs/planning/{SPEC,TECHNICAL_DESIGN,IMPLEMENTATION_PLAN}.md`, `docs/tasks.md`, `docs/testing.md`, and a "Perry fork" section in `AGENTS.md`.
  - `docs/reference/BUILD.md`: GTK-free build and a Mac ↔ Windows walkthrough.
  - `docs/reference/UPSTREAM_SURVEY.md`: upstream issues and PRs on clipboard, remap, scroll and gestures.
  - `tools/gesture-probe/`: a standalone macOS dev tool for Spikes S1/S2. It runs a raw-FFI event tap (listen-only, plus an optional active tap that drops only gesture or scroll events), reads MultitouchSupport frames via dlopen, and writes JSONL traces and per-gesture summaries.
- **Impact**:
  - The GTK-free macOS build is confirmed.
  - The plan is corrected: peers talk over DTLS/UDP only, the config write-back erases unknown keys, and clipboard needs its own channel.
  - Upstream defects affecting Mac ↔ Windows are recorded: no peer certificate check when connecting, dropped key releases on Windows, an infinite `SendInput` retry, and mouse buttons held on leave.
- **Validation**:
  - macOS, GTK-free: `cargo build [--release] --no-default-features` pass, and test/clippy pass with `--exclude lan-mouse-gtk`. Clippy `-D warnings` fails on an unused `start_service`.
  - gesture-probe: `cargo build --locked`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test` (13 tests) pass.
  - Smoke runs without permissions: the listen-only tap installs, and multitouch starts and stops. A consume run correctly refuses (exit 1, nothing dropped).
  - Two Codex review rounds; the findings are fixed or documented as known limitations in the probe README.
  - Not run: Windows build, the daemon on the Mac, any run with Input Monitoring or Accessibility granted, or real gestures.

## 2026-12-07: App shell decision and tray core (Phase 0.5, unit A1)

The user decided Perry runs as an app (menu bar / notification area, a simple dropdown) and created the public fork https://github.com/notsonata/perry (`origin`).

- **Changes**:
  - ADR `docs/decisions/0001-app-shell.md` (from an advisor consult) and Phase 0.5 in the plan.
  - A new workspace crate `perry-tray` (binary `perry`). It uses tao + tray-icon/muda, with rfd dialogs on macOS and MessageBoxW on Windows. It spawns or adopts `lan-mouse daemon` and drives it over `lan-mouse-ipc` with a per-session reader and writer. The dropdown has status, per-peer activate and position, copy fingerprint, approve connection, re-enable capture/emulation, open config and logs, restart and quit. It has a single-instance guard. The state and menu model are pure and unit-tested.
  - `lan-mouse-ipc/src/listen.rs`: the daemon writes whole event lines (`write_all`) and drops a frontend that does not read within 1 s.
- **Impact**: A runnable menu bar app on macOS. On Windows it compiles; packaging (A3) and macOS bundling, signing and permissions (A0/A2) are still to do.
- **Validation**:
  - fmt, clippy `-D warnings` (macOS and `x86_64-pc-windows-msvc`), 45 tests, and the upstream GTK-free build all pass.
  - Mac smoke runs: the daemon was spawned and synced over IPC, a second instance exits, and Quit leaves no daemon.
  - Two Codex review rounds; the findings are fixed or tracked in `docs/tasks.md`.
  - Not verified: menu clicks, dialogs, and anything at runtime on Windows.
