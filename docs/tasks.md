# Tasks

Plan: [planning/IMPLEMENTATION_PLAN.md](planning/IMPLEMENTATION_PLAN.md). Phases 1–5 are tracked here once Phase 0 passes its go/no-go gate.

## Windows PC handoff (for a T3 thread on the PC)

Work that needs the Windows machine, in order. Read `AGENTS.md`, `docs/reference/BUILD.md`, `docs/decisions/0001-app-shell.md` and this file first.

1. **Build (tasks 0.1/0.2):** install Rust (MSVC toolchain) and the Visual Studio Build Tools, then run `cargo build --release --no-default-features` and `cargo build --release -p perry-tray`. Record the exact commands, times and any errors in the Windows section of `docs/reference/BUILD.md`, which is not yet verified.
2. **Tray runtime check (A1 on Windows):** put `perry.exe` next to `lan-mouse.exe` and run it. Check that:
   - the icon appears;
   - the daemon starts with no console window;
   - the menu shows status, and the approval dialog defaults to No (Enter, Esc and close all ignore);
   - a second `perry.exe` exits;
   - Quit stops the daemon.
   Report what works and what doesn't.
3. **Vanilla two-way control (task 0.1):** pair with the Mac, which runs the same commit, and confirm PC mouse → Mac and Mac trackpad → PC.
4. **A3 Windows packaging:** a kill-on-close Job Object for the daemon child, launch at login through `HKCU\...\Run`, an icon resource, and a zip into `%LOCALAPPDATA%\Programs\Perry\`.

Coordination: the macOS unit A2 (bundle, signing, permissions, launch at login on macOS) is being built on the Mac at the same time. Keep Windows code in Windows-only modules (e.g. `perry-tray/src/windows/`, `scripts/windows/`), and keep edits to shared files (`perry-tray/src/app.rs`, `supervisor.rs`, `platform.rs`) to small hook lines.

## Next: App shell (menu bar / notification-area app)

### [P0] App shell architecture

Decided on 2026-12-07: [ADR 0001](decisions/0001-app-shell.md). Units A0–A4 are listed in `planning/IMPLEMENTATION_PLAN.md` (Phase 0.5).

- **Files**: docs/decisions/0001-app-shell.md, docs/planning/
- **Context**: macOS permissions should attach to an app instead of a terminal, and daily use should need no terminal.
- **Status**: Done

### [P0] A1 Tray core (`perry-tray`)

The event loop, IPC reader thread, pure menu-state reducer with unit tests, daemon spawn/attach/restart/stop, dialogs and logs.

Integrated 2026-12-07. Checks pass: fmt, clippy `-D warnings` (macOS and the `x86_64-pc-windows-msvc` target), 29 tests, and the upstream GTK-free build. A smoke run on the Mac spawned the daemon, synced over IPC and stopped the daemon cleanly on SIGINT. Not yet verified: menu clicks, the approval dialog, peer entries at runtime, and anything on Windows.

Codex reviewed it twice (2026-12-07). The second round found no blocking issues.
- **Round 1, fixed:**
  - the Windows approval dialog defaulted to Allow (blocking);
  - an approval was not bound to its IPC session;
  - Quit during a restart could spawn a daemon;
  - IPC writes blocked the UI thread;
  - Windows menu rebuilds happened while the popup was open;
  - concurrent startup (the single-instance guard moved here from A3);
  - truncated IPC frames.
- **Round 2, fixed:**
  - the single-instance guard now fails closed and uses the Windows `Global\` namespace;
  - queued requests of an abandoned session are discarded and Quit drops the session first;
  - a late Windows click on a just-replaced menu is honored, except for actions on a peer;
  - the daemon drops a frontend that does not read an event within 1 s.
- **Accepted or deferred:**
  - stale client handles after a config reload (follow-up below);
  - after a forced tray exit the daemon is left running and gets adopted. This needs the Windows Job Object (A3) and, on macOS, an IPC `Shutdown` request (follow-up below);
  - a reader thread of an abandoned session lingers until the stuck daemon writes or exits (`lan-mouse-ipc` has no way to shut its socket down).
- **Upstream code touched:** `lan-mouse-ipc/src/listen.rs` (`write_all` plus a per-frontend send timeout). It is a candidate upstream PR.

Checks pass: fmt, clippy `-D warnings` on macOS and the Windows target, 45 tests, and the upstream GTK-free build. Not verified: menu clicks, dialogs, and anything at runtime on Windows.

- **Files**: perry-tray/, Cargo.toml (workspace member), Cargo.lock, lan-mouse-ipc/src/listen.rs
- **Context**: First unit of Phase 0.5.
- **Status**: Done (runtime checks of the menu and dialogs happen with A2/A3 on real machines)

### [P2] Follow-up: IPC `Shutdown` request

The tray cannot stop a daemon it adopted (for example one left running after a forced tray exit), because `lan-mouse-ipc` has no shutdown request. A one-variant `FrontendRequest::Shutdown` handled in `src/service.rs` would fix this. It is a small hook and a candidate for upstream.

- **Files**: lan-mouse-ipc/src/lib.rs, src/service.rs, perry-tray/src/app.rs
- **Context**: Raised by the second A1 review.
- **Status**: Active (not scheduled)

### [P2] Follow-up: client handles are reused after a config reload

The daemon keeps clients in a `Slab` and recreates all of them when `config.toml` changes on disk, so a handle can move to a different peer. A menu click that lands between the reload and the tray processing the new events can therefore act on the wrong peer. The effect is limited to activating or moving it (visible and reversible); it can never authorize anything. The window is milliseconds, right after an external edit of `config.toml`. Fix options: handles that are never reused within a process, or a generation check in the request. Both are small daemon-side hooks and candidates for upstream.

- **Files**: src/client.rs, src/service.rs, lan-mouse-ipc
- **Context**: Raised as blocking by the A1 review; downgraded with the reasoning above.
- **Status**: Active (not scheduled)

### [P0] A0 / A2 macOS bundle, signing and permissions

A self-signed code-signing identity, the bundle script, the privacy port and launch at login. A0 needs the user at the Mac (creating the certificate in the login keychain, granting permissions).

Found in A1: without Accessibility, the daemon falls back to a dummy emulation backend and still reports "Emulation: Enabled". The tray's status line must use its own `AXIsProcessTrusted` check.

- **Files**: perry-tray/src (macOS), scripts/ (bundle), docs/reference/BUILD.md
- **Context**: Permission grants must survive rebuilds.
- **Status**: Blocked on A1 and on the user's go-ahead for the certificate

### [P0] A3 Windows packaging

A no-console child in a Job Object, the Run key, an icon resource and a zip. The GUI subsystem, `CREATE_NO_WINDOW` and the single-instance guard are already in A1.

- **Files**: perry-tray/src (Windows), scripts/
- **Context**: Needs the user on the PC to verify.
- **Status**: Blocked on A1

## Phase 0: Fork, build, spikes

### [P0] 0.1 Fork upstream and run vanilla two-way control

Local clone of `feschber/lan-mouse` at `69958c6` (remote `upstream`). Public fork https://github.com/notsonata/perry created by the user on 2026-12-07 and added as `origin` (its `main` is at `69958c6`; nothing pushed yet). Still needed: a build and run on Windows, and confirmation that PC mouse → Mac and Mac trackpad → PC both work unmodified. Both machines must run the same build (upstream #559).

- **Files**: repository root
- **Context**: Baseline before any fork changes.
- **Status**: Active (waiting on user: Windows machine)

### [P0] 0.2 GTK-free build on macOS and Windows

Verify a daemon/CLI build without GTK and document it in `docs/reference/BUILD.md`.

macOS verified 2026-12-07: `cargo build [--release] --no-default-features` passes; test/clippy need `--workspace --exclude lan-mouse-gtk --no-default-features`; clippy with `-D warnings` fails on an unused `start_service` in GTK-free builds. Daemon start, permissions and live CLI use are not yet verified on the Mac. Windows steps are written but unverified.

- **Files**: docs/reference/BUILD.md
- **Context**: GTK4 is heavy to install on Windows; the MVP needs no GUI.
- **Status**: Active (waiting on user: Windows build, daemon run on the Mac)

### [P0] 0.3 Upstream survey

Survey upstream issues, PRs and branches for clipboard, remap, scroll, gestures and stuck-key work; record in `docs/reference/UPSTREAM_SURVEY.md`.

Done 2026-12-07. Summary: no merged clipboard (open PR #555 is the base candidate); remapping PRs #483/#538 are global and sender-side, so per-peer receiver-side remap is new work; scroll direction fixes are merged, per-peer per-axis inversion is not; nothing upstream on gestures.

- **Files**: docs/reference/UPSTREAM_SURVEY.md
- **Context**: Build on or contribute to existing work instead of duplicating it.
- **Status**: Done

### [P0] 0.6 Decide which upstream fixes to pull in before Phase 1

The survey found defects in our tree that affect a Mac ↔ Windows pair (listed under "Upstream baseline" in `planning/TECHNICAL_DESIGN.md`): no peer-certificate verification on outgoing connections (#533), dropped key releases in Windows capture (#523), an infinite `SendInput` retry on Windows (#516), and held mouse buttons not released on leave (#572); reconnect work in #562. Decide per item: cherry-pick the open PR, reimplement, or wait for upstream.

- **Files**: src/connect.rs, input-capture/src/windows.rs, input-emulation/src/windows.rs
- **Context**: Phase 1's stuck-key acceptance tests and Phase 3's clipboard security depend on these.
- **Status**: Active (decision needed from the user)

### [P0] 0.4 Spike S1: gesture source on macOS

Build `tools/gesture-probe`, run the S1 procedure on the Mac (alone, while Lan Mouse sends to the PC, and with consume tests), then write the ADR in `docs/decisions/`.

- **Files**: tools/gesture-probe/, docs/decisions/
- **Context**: Go/no-go gate for Phase 2.
- **Status**: Active. Probe tool done 2026-12-07 (two Codex review rounds; build, clippy `-D warnings`, fmt and 13 unit tests pass). Waiting on the user for the hardware run: grant the terminal Input Monitoring and Accessibility, then follow `tools/gesture-probe/README.md`. Consume mode and real multi-finger frames have never run with permissions.

### [P0] 0.5 Spike S2: scroll direction

Record the sign of vertical/horizontal scroll deltas Mac → PC and PC → Mac with natural scrolling on. Upstream's macOS capture already normalizes for natural scrolling (field 137), so the expected outcome is that no inversion is needed by default; confirm on hardware.

- **Files**: docs/decisions/ (S1 ADR) or docs/reference/
- **Context**: Sets defaults for `scroll.invert_*`.
- **Status**: Active (needs the user with both machines)
