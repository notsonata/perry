# Perry: Implementation Plan

Related: [SPEC.md](SPEC.md), [TECHNICAL_DESIGN.md](TECHNICAL_DESIGN.md), [../testing.md](../testing.md), [../tasks.md](../tasks.md).

Each phase is one focused branch and PR. A phase is done only when its acceptance criteria pass on the real Mac + PC and the manual checklist has been run and reported.

## Phase 0: Fork, build, spikes (decision gate)

Tasks

1. Fork upstream, then build and run it unmodified on both machines. Confirm vanilla two-way control works (PC mouse → Mac, Mac trackpad → PC).
2. Find out whether a GTK-free build (CLI/daemon) is possible on macOS and Windows, and document the build steps for both in `docs/reference/BUILD.md`.
3. Check upstream issues, PRs and branches for in-progress clipboard, remap or scroll work. Prefer building on or contributing to it over duplicating. Output: `docs/reference/UPSTREAM_SURVEY.md`.
4. **Spike S1: gesture source on macOS.** While Lan Mouse capture is active and sending to the PC, log for each gesture (2-finger horizontal swipe, 3-finger swipes, 4-finger swipes, pinch):
   - (a) what the existing CGEventTap sees (scroll events with phases? magnify/gesture event types? nothing?);
   - (b) what raw frames from `MultitouchSupport.framework` look like;
   - (c) whether macOS still performs the gesture locally (Mission Control, Spaces, Safari back) while capture is active.

   Tool: `tools/gesture-probe` (see its README for the procedure). Output: an ADR in `docs/decisions/` choosing the touch source (event-tap events, raw frames, or a mix) and documenting which local Mac gestures the user must disable, if any.
5. **Spike S2: scroll direction.** Record the sign of vertical/horizontal deltas Mac → PC and PC → Mac with macOS natural scrolling on, to set correct defaults for `scroll.invert_*`.

Acceptance

- Both builds documented and reproducible.
- ADR for S1 committed; S2 findings recorded in that ADR or a reference doc.
- Go/no-go on the gesture approach. If S1 shows gestures cannot be captured without the Mac also acting on them, stop and revisit scope before Phase 2.

## Phase 0.5: App shell (menu bar / notification-area app)

Decision: [../decisions/0001-app-shell.md](../decisions/0001-app-shell.md). Runs in parallel with the Phase 0 hardware spikes (disjoint files).

| Unit | Content | Complexity |
|---|---|---|
| A0 macOS spike (gate) | Self-signed signing identity; two-binary bundle; grant survives a rebuild; the child is attributed to the app; a fresh child sees a new grant without an app relaunch; SMAppService under self-signing | ~15, needs the user at the Mac |
| A1 tray core | `perry-tray` crate: event loop, IPC reader thread, pure menu-state reducer (unit-tested), daemon spawn/attach/restart/stop, dialogs, logs | 20 |
| A2 macOS | Bundle + sign script, `macos_privacy.rs` port, launch at login, `Info.plist` | 25 |
| A3 Windows | GUI subsystem, `CREATE_NO_WINDOW` + Job Object, Run key, icon resource, single instance, zip | 20, needs the user at the PC |
| A4 docs | `BUILD.md` app sections, manual checklist | <15 |

Acceptance

- Launching the app (Finder on macOS, `perry.exe` on Windows) shows the icon with no terminal or console window. The daemon starts (or an existing one is adopted) and the menu shows its status and peers.
- Pairing works from the menu: copy this device's fingerprint, then approve the other machine's connection attempt in a dialog.
- Activating a peer from the menu works; Quit stops the daemon the app started.
- macOS: permissions are granted to Perry.app, still hold after a rebuild with the same signing identity, and the status line says when they are missing.
- Launch at login works on both machines.
- Vanilla two-way control (Phase 0 task 1) works with both machines running the app.

## Phase 1: Remap + scroll inversion

Tasks

1. Config structs and parsing for `remap` and `scroll`, with validation errors at load.
2. Receiver-side transform applied to incoming key and scroll events before emulation, keyed by the sending peer.
3. Modifier release safety: when control leaves a machine or the peer disconnects, release every key the receiver believes is held. Upstream already releases on disconnect; verify and extend to edge-cross.

Acceptance

- With `meta = "ctrl"`, Cmd+C on the Mac keyboard copies on the PC; Cmd+Tab does not get stuck.
- Inverting each axis independently behaves as configured in both directions.
- Moving the cursor across the edge while holding Cmd leaves no stuck modifier on either machine.

Automated tests: unit tests for the remap table and scroll transform; config parse tests including invalid input.

## Phase 2: Gesture shortcuts

Tasks

1. `tools/gesture-recorder`: record labeled traces (e.g. `swipe-3-up-01.json`) from the chosen touch source. Commit about 5 traces per gesture plus near-miss traces (slow drags, diagonal scrolls, resting thumb).
2. `gesture-recognizer`: state machine over touch frames.
   - A stable finger count is required for a short settle window before classifying.
   - Swipe: centroid displacement ≥ `swipe_min_distance`, dominant axis ≥ `swipe_axis_ratio`, within `swipe_max_duration_ms`.
   - Pinch: mean distance from centroid changes by ≥ `pinch_min_scale`; emits Begin/Delta/End.
   - Cooldown after a swipe fires; one physical swipe = one event.
3. Protocol: add `Gesture` events; bump the version.
4. `gesture-capture` (macOS): run only while sending to a peer; feed the recognizer; send events.
5. Two-finger horizontal swipe vs horizontal scroll: if `swipe_suppresses_scroll`, horizontal scroll from that gesture is not forwarded once a swipe is recognized. Vertical two-finger scrolling is never affected.
6. `gesture-actions` (Windows): config lookup; key combos via `SendInput` with guaranteed release; pinch → Ctrl+wheel steps proportional to `scale_delta`.

Acceptance

- Recognizer unit tests pass on all recorded traces: every labeled gesture recognized, zero false positives on near-miss traces.
- On the real setup: 2-finger swipe goes back/forward in Edge and Chrome; 3-finger up opens Task View; 3-finger left/right switches desktops; pinch zooms a browser page.
- Normal 2-finger scrolling on the PC still feels unchanged in at least a browser, File Explorer and VS Code.
- Changing an action in `config.toml` takes effect after restart (hot reload is not required).

Manual checklist (report results per item): each gesture × 5 attempts, counting hits and misfires; one minute of ordinary scrolling and reading with no accidental navigation.

## Phase 3: Clipboard (text)

Tasks

1. Clipboard watcher per OS (macOS: poll `NSPasteboard.changeCount`; Windows: clipboard format listener).
2. Send on local change; apply on receive; use sequence numbers or a content hash to avoid echo loops.
3. Size cap (e.g. 1 MB) with a log line when exceeded.

Acceptance

- Copy on either machine, paste on the other, within 1 s.
- No ping-pong loop after 50 rapid copies.
- Copying a large file's contents beyond the cap does not freeze either side.

## Phase 4: Hardening

- Reconnect after sleep/wake on both machines.
- Liveness: release keys and stop gesture capture when the peer goes unreachable.
- Latency logging (optional) to compare against vanilla upstream.
- Packaging polish beyond Phase 0.5 (an installer, release automation). Launch at login and the app bundles moved to Phase 0.5.

## Phase 5 (optional, separate): Audio

Out of the MVP. Candidate design: a separate crate, Windows WASAPI loopback capture → Opus or raw PCM over UDP → macOS CoreAudio output, and the reverse via ScreenCaptureKit audio capture. Decide after using Phases 1–4 day to day; an off-the-shelf tool (VBAN, SonoBus) may be good enough.

## Open questions

1. GTK-free build feasibility on macOS/Windows (Phase 0, task 2).
2. Touch source choice (Spike S1).
3. Correct swipe direction convention relative to macOS natural scrolling (Spikes S1/S2).
4. Whether to upstream remap/scroll inversion as PRs to lan-mouse instead of keeping them fork-only.
