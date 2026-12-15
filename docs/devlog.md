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

## 2026-12-07: macOS app bundle, signing and permissions (Phase 0.5, unit A2)

- **Changes**:
  - `scripts/macos/create-signing-identity.sh`: a self-signed "Perry Local Code Signing" identity in a dedicated keychain, with no login-keychain, trust or search-list changes. Secrets stay off argv, re-runs are idempotent and serialized, and each run ends with a test signature.
  - `scripts/macos/build-app.sh [--install]`: builds and signs `Perry.app` (`io.github.notsonata.perry`), checks that the designated requirement is pinned to the certificate, and installs atomically with an inode-checked backup and restore. It refuses on overlapping paths and while Perry is running.
  - perry-tray: Accessibility, Input Monitoring and Post Event handling (revoke stops the owned daemon from the watcher thread), launch at login via SMAppService, and "Relaunch Perry". It reclaims its own orphaned daemon by provenance record (pid + start time + path).
  - `src/service.rs`: the daemon no longer loses a SIGINT that arrives while it handles another event.
  - README rewritten for Perry.
- **Impact**: Perry can be built, signed and installed as a menu bar app whose macOS permission grants should survive rebuilds. On-hardware confirmation is the A0 checklist.
- **Validation**:
  - fmt, clippy `-D warnings` (macOS and Windows target), 96 tray tests, and the GTK-free build all pass.
  - Scripted script tests used throwaway keychains and temporary install directories, covering interruption, rollback, overlap and the running-app checks. The real identity was only re-checked.
  - Reviews: three Codex rounds plus Fable as second reviewer (destructive operations).
  - Not run: install to `/Applications`, launching the app, real permission prompts, and launch at login.

## 2026-12-15: Remap, stuck-input fixes, peer verification, icon, first install

- **Changes**:
  - Receiver-side modifier remap and scroll inversion per sender: `[incoming.default]` and `[incoming."<fingerprint>"]` (`input-emulation/src/transform.rs`). Held keys and mouse buttons are released on leave, handoff, disconnect, settings change and shutdown. Based on lan-mouse #483, #538 and #572.
  - Windows: capture no longer drops key releases (`input-capture/src/coalesce.rs`); `SendInput` is tried once, and refused releases are retried every 250 ms (`input-emulation/src/held_input.rs`); the hook thread's message queue exists before it is used (idea from #549).
  - Outgoing connections check the peer's certificate fingerprint inside the DTLS handshake (based on #533). A refused peer shows up as an approval in the menu.
  - Input is accepted only from the connection a peer last entered through, and not after a handoff (`src/emulation.rs`).
  - Config: saves that replace the file are picked up, half-written files are ignored, and an invalid file at startup is kept as `config.toml.bak`.
  - Icon: a straight-line platypus (`design/icons/platypus`), drawn in code with idle, active and attention states, plus `AppIcon.icns`. A new `FrontendEvent::Controlling` tells the tray when this computer controls the other one. Earlier design rounds were deleted at the user's request (still in git at `4b066bf`).
- **Impact**: Mac Cmd can act as Ctrl on the PC. Perry is installed on the Mac; its permission grants survived an update.
- **Validation**:
  - fmt, clippy (macOS; Windows target for the Windows crates and the tray), and 204 tests.
  - Two Codex review rounds, plus a Fable review of the certificate check. The last fixes after round two (input gate, single config read) were tested but not reviewed again.
  - On the Mac: installed, launched, all three permissions granted, real capture and emulation backends in use.
  - Not run: anything on Windows, two machines connected, menu clicks, launch at login.

## 2026-12-16: Menu and settings window, even scrolling, clipboard privacy

- **Changes**:
  - Menu and settings window, the same on both systems (ADR 0005): `perry-tray/src/{menu,supervisor,window_host,control}.rs` and `perry-tray/src/window/`. Start, Stop (kept across restarts) and Restart, devices, approvals, input settings, general settings, log viewer, log rotation, "Detailed logs". Windows: launch at login, and the service ends with the app (job object).
  - `IncomingSettings` over `lan-mouse-ipc` changes `[incoming.default]`. Config saves replace the file in one step; a mistake in the file is reported and copied before it is overwritten.
  - "Sync settings…" gives other devices the mouse and keyboard settings of this one, over the existing connection (`src/settings_sync/`, ADR 0005 decision 8).
  - Touchpad scrolling on Windows is played out evenly, about 30 ms behind the sender (ADR 0003, decision 3). Scroll events carry the sender's time.
  - Clipboard (ADR 0004): received text stays out of the clipboard histories and cloud clipboards, and a cleared clipboard is cleared on the other machine too.
  - Nothing typed is logged above `trace` any more. The dummy backend, which the Mac uses without the Accessibility permission, had logged every event.
- **Validation**:
  - fmt, clippy (macOS, and the Windows target for the Windows crates), 519 tests on the Mac; the Windows tests on the PC.
  - Four review rounds with Claude Opus, as Codex was out of usage. The findings are fixed.
  - Not run: the checklists in `docs/tasks.md`, which need the user.
