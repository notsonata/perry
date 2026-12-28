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
3. **Two-way control (task 0.1):** pair with the Mac, which must run the same commit (see "Pairing with the Perry app" in BUILD.md), and confirm PC mouse → Mac and Mac trackpad → PC.
   - **Remap:** put `[incoming.default]` with `remap = { meta = "ctrl", ctrl = "meta" }` in the PC's config. Cmd+C on the Mac copies on the PC, Cmd+Tab does not stick, and crossing the edge while holding Cmd or a mouse button leaves nothing stuck on either side.
   - **No lost releases (PC → Mac):** hold Shift, shake the mouse hard for 5 s, release, cross back. Nothing stays held on the Mac. Repeat with a mouse button.
   - **Admin windows (Mac → PC):** with Task Manager or an admin terminal focused, type from the Mac. Perry stays responsive and logs one "refused" warning, not a flood. Press a key in a normal window, focus the admin window, release it, go back: the key is released.
   - **Approval:** remove the Mac's key on the PC, cross the edge, approve again from the menu. It works without a restart.
4. **A3 Windows packaging:** an icon resource and a zip into `%LOCALAPPDATA%\Programs\Perry\`. (Job Object and launch at login are done, see "Menu and settings window".)

Keep Windows code in Windows-only modules (e.g. `perry-tray/src/windows/`, `scripts/windows/`), and keep edits to shared files (`perry-tray/src/app.rs`, `supervisor.rs`, `platform.rs`) to small hook lines.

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
  - after a forced tray exit the daemon is left running. Since A2, macOS reclaims it: the next Perry identifies its own daemon binary through the IPC socket's peer PID, stops it and spawns a fresh child. Windows still needs the Job Object (A3);
  - a reader thread of an abandoned session lingers until the stuck daemon writes or exits (`lan-mouse-ipc` has no way to shut its socket down).
- **Upstream code touched:** `lan-mouse-ipc/src/listen.rs` (`write_all` plus a per-frontend send timeout) and `src/service.rs` (the `ctrl_c()` future is now created once, so a SIGINT that arrives while the daemon is handling another event is no longer lost; found during A2). Both are candidate upstream PRs.

Checks pass: fmt, clippy `-D warnings` on macOS and the Windows target, 45 tests, and the upstream GTK-free build. Not verified: menu clicks, dialogs, and anything at runtime on Windows.

- **Files**: perry-tray/, Cargo.toml (workspace member), Cargo.lock, lan-mouse-ipc/src/listen.rs
- **Context**: First unit of Phase 0.5.
- **Status**: Done (runtime checks of the menu and dialogs happen with A2/A3 on real machines)

### [P2] Follow-up: IPC `Shutdown` request

The tray cannot stop a daemon it adopted from somewhere else (for example one started from a terminal), because `lan-mouse-ipc` has no shutdown request. Perry's own orphans are already reclaimed on macOS (A2), but by signal: the PID is re-verified (pid + start time + path) right before each signal, yet macOS has no pidfd, so a PID reused within that microsecond window would be hit. This is accepted for now; a `Shutdown` request sent over the daemon's own IPC connection removes the race. A one-variant `FrontendRequest::Shutdown` handled in `src/service.rs` would fix this. It is a small hook and a candidate for upstream.

- **Files**: lan-mouse-ipc/src/lib.rs, src/service.rs, perry-tray/src/app.rs
- **Context**: Raised by the second A1 review.
- **Status**: Active (not scheduled)

### [P2] Follow-up: client handles are reused after a config reload

The daemon keeps clients in a `Slab` and recreates all of them when `config.toml` changes on disk, so a handle can move to a different peer. A menu click that lands between the reload and the tray processing the new events can therefore act on the wrong peer. The effect is limited to activating or moving it (visible and reversible); it can never authorize anything. The window is milliseconds, right after an external edit of `config.toml`. Fix options: handles that are never reused within a process, or a generation check in the request. Both are small daemon-side hooks and candidates for upstream.

- **Files**: src/client.rs, src/service.rs, lan-mouse-ipc
- **Context**: Raised as blocking by the A1 review; downgraded with the reasoning above.
- **Status**: Active (not scheduled)

### [P0] A0 / A2 macOS bundle, signing and permissions

A self-signed code-signing identity, the bundle script, the privacy port and launch at login. A0 needs the user at the Mac to grant permissions.

A2a (signing identity and bundle script), done 2026-12-07:
- The user approved the certificate. `scripts/macos/create-signing-identity.sh` created "Perry Local Code Signing" (SHA-1 `AAF1A334F66376021320CC15348F4EC5221274ED`). It lives in a dedicated keychain under `~/Library/Application Support/Perry/signing/`, not in the login keychain, and the search list is unchanged. A re-run reuses it.
- `scripts/macos/build-app.sh [--install] [--adhoc]` builds and signs `target/macos/Perry.app`. Two builds gave the same designated requirement (`identifier "io.github.notsonata.perry" and certificate leaf = H"aaf1a334…"`) with different cdhashes, and `codesign --verify --deep --strict` passes.
- Documented in `docs/reference/BUILD.md` ("macOS app (Perry.app)").
- Not run: `--install` and launching the app.
- Waiting on the user: the A0 checklist in BUILD.md (grants, a grant surviving a rebuild, the daemon child's attribution, a fresh daemon after a grant, launch at login after a reboot).

A2b (permissions and launch at login in `perry-tray`), integrated 2026-12-07:
- Accessibility, Input Monitoring and Post Event checks and prompts, ported from `lan-mouse-gtk/src/macos_privacy.rs` and polled every 2 s.
- On a grant, the spawned daemon restarts (an adopted one gets `EnableCapture`/`EnableEmulation`). Revoking Accessibility kills the spawned daemon at once and holds respawns until access is granted again.
- The status lines say "needs …" instead of trusting the daemon's "Enabled" (A1 found that the daemon falls back to a dummy emulation backend and still reports "Enabled"). There are "Grant …" items and a "Relaunch Perry" item (bundle only).
- "Launch at login" uses `SMAppService.mainApp` (hidden outside a bundle); the Windows side is a `TODO(A3)` stub.
- Checks: 66 tests, plus clippy `-D warnings` on macOS and the Windows target. Nothing has run on the real Mac yet.

- **Files**: perry-tray/src (macOS), scripts/macos/ (bundle, signing), docs/reference/BUILD.md
- **Context**: Permission grants must survive rebuilds.
Review history: round 1 (Codex) had 2 blocking and 5 important findings; round 2 (Codex, plus Fable as second reviewer for the destructive operations) had 3 blocking (per Codex) and 8 important findings. Round 3 (a focused Codex check) had 4 blocking findings. Three were fixed (symlinked install/build overlap, inode-checked rollback, record temp file and watcher threading), along with the important ones. One was accepted: PID reuse between verification and signal (see the IPC `Shutdown` follow-up). The round-3 fixes were tested by the workers but not reviewed again; the threat model is a single-user Mac where the user's own processes are trusted. Remaining accepted limitations are listed in `docs/reference/BUILD.md` and `perry-tray/README.md`.

What the fixes added:
- **Install:** an atomic install with a verified swap, rollback driven by explicit progress flags, a refusal when build and install paths overlap, and a "Perry is running" check by real executable path.
- **Signing:** designated-requirement verification on every build, and a test signature on every setup run.
- **Tray:** orphan reclaim only by provenance record (pid + start time + path), revocation handled directly on the watcher thread, and login-item polling on its own thread.
- **Daemon (upstream):** `src/service.rs` no longer loses a SIGINT.

First real launch, 2026-12-15 (installed with `build-app.sh --install`, opened with `open`): the user granted Accessibility, Input Monitoring and Post Event within seconds. Perry saw each grant and restarted the daemon, which then used the real macOS capture and emulation backends. So the daemon child gets Perry's grants (A0 c), and a fresh daemon sees a new grant without relaunching the app (A0 d). The same day, an update with a different build and the same signing identity kept all grants without a prompt (A0 b). Still open: launch at login (A0 e), revoking Accessibility, menu clicks, and the firewall prompt (the macOS firewall is on and `lan-mouse` is not listed yet).

For agents: start the installed app with a clean environment (`env -i HOME="$HOME" USER="$USER" PATH=/usr/bin:/bin open /Applications/Perry.app`). A plain `open` from an agent shell was killed (SIGKILL, with its daemon) when the agent's turn ended.

- **Status**: Active (A2 done, installed and running; A0 a to d confirmed; e open)

### [P0] A3 Windows packaging

A no-console child in a Job Object, the Run key, an icon resource and a zip. The GUI subsystem, `CREATE_NO_WINDOW` and the single-instance guard are already in A1.

- **Files**: perry-tray/src (Windows), scripts/
- **Context**: Needs the user on the PC to verify.
- **Status**: Ready to start on the PC

## Phase 0: Fork, build, spikes

### [P0] 0.1 Fork upstream and run vanilla two-way control

Local clone of `feschber/lan-mouse` at `69958c6` (remote `upstream`). Public fork https://github.com/notsonata/perry created by the user on 2026-12-07 and added as `origin` and kept up to date. Still needed: a build and run on Windows, and confirmation that PC mouse → Mac and Mac trackpad → PC both work unmodified. Both machines must run the same build (upstream #559).

Confirmed 2026-12-15 with Perry's own build on both machines (PC above the Mac): paired through the menu approvals on both sides, then control crossed in both directions repeatedly, with no warnings in the Mac's log once connected. The remap works on the PC (user, 2026-12-15): Cmd acts as Ctrl. Still to check from the handoff list: nothing sticks when crossing with a key or button held, lost releases, admin windows.

- **Files**: repository root
- **Context**: Baseline before any fork changes.
- **Status**: Done (two-way control works; remaining PC checks are in the handoff list)

### [P1] Dropped letters, bad pointer feel, sluggish scrolling (Mac controls PC)

Reported 2026-12-15. Recorded on both machines and compared event by event; numbers, causes and the design are in [ADR 0003](decisions/0003-reliable-input-stream.md). In short: the Mac's Wi-Fi loses 1 to 4% of the events and every loss was final; Windows scaled movement to 62.5%; apps trail 100 ms behind wheel events.

- **Files**: input-stream/, src/{connect,capture,listen,emulation}.rs, input-emulation/
- **Context**: Daily usability. Replaces the earlier entry about lag, which had blamed the network delay alone.
- **Follow-up 2026-12-16**: the user found pointer and typing good and scrolling "skipping a bit". Steps arrive bunched after short Wi-Fi gaps, so the PC now plays them out evenly, about 30 ms later (ADR 0003, decision 3). To check: slow scrolling and flicks are smooth and stop promptly; a click while scrolling; no CPU use when idle.
- **To check on the PC**: typing over Wi-Fi loses nothing; pointer distance matches the Mac's; scrolling in a browser, Explorer and an old-style program; the first scroll after a start; scrolling in an admin window that came to the front without moving the pointer; no scrolling goes on by itself after an error.
- **Status**: Active (built and reviewed on 2026-12-15, to be tested on both machines)

### [P0] Menu and settings window

Asked for 2026-12-15: a menu bar / taskbar UI that is the same on both systems, with start, stop, restart, settings and logs. Design: [ADR 0005](decisions/0005-menu-and-settings-window.md).

To check on both machines: menu texts, Start/Stop/Restart; Stop survives quitting and reopening Perry; "Settings…" and "Logs…" open one window that comes to the front, also when it was minimised; the window ends on Quit; every page; "Detailed logs" restarts the service; light and dark.
- **Mac:** revoking and granting Accessibility while stopped starts nothing; the faded icon of the stopped state is readable; Cmd+Q right after moving a slider keeps the change; the window shows in the Dock and Cmd+Tab with Perry's icon, the app itself does not.
- **PC:** no console window flashes; ending `perry.exe` in the Task Manager ends `lan-mouse.exe` too; launch at login after a restart; sharp text at 150%; the UAC switch; a log over 5 MB rotates while the service runs.

- **Sync settings** (asked for 2026-12-16, ADR 0005 decision 8): "Sync settings…" under Mouse & keyboard gives checked devices the same settings. To check: both directions; right after both have started, before any edge was crossed; with Perry stopped on the other side, then "Try again". Follow-up: if a device's address is changed while the old address still answers, input and sync stay with the old connection until it ends.

- **Files**: perry-tray/, lan-mouse-ipc/src/lib.rs, src/{config,service}.rs, src/settings_sync/
- **Status**: Active (built and reviewed on 2026-12-16, to be tested on both machines)

### [P1] Sound, camera and files

Asked for 2026-12-16. Design and order: [ADR 0007](decisions/0007-sound-camera-files.md).

Dragging files comes first: [ADR 0008](decisions/0008-dragging-files.md). Built for both systems and both directions, and reviewed on 2026-12-25 (the service and the helper `perry --files` apart; no blocking or high findings, the medium and six of the low ones fixed, two low ones written down in the ADR). Off by default: "Drag files between devices" on the page General, on both machines.

Tested by the user on 2026-12-25 with the Mac's trackpad: between Finder and Explorer both directions work. Dropping into other apps works since they get copies (ADR 0008). Then asked for: from anywhere to anywhere, both ways. Built the same day, and confirmed by the user in both directions: files that an app only promises or describes (browser pictures, attachments, mails, zip folders) as the source on both systems, and programs on the PC that only take files on the disk.

To check on the machines, in this order:
- **Before switching it on:** crossing, dragging windows, selecting text up to the edge, and clicks are as before.
- **Switch on:** no new permission prompt, window or Dock icon; the Mac's firewall may ask, as the helper listens.
- **PC to Mac and Mac to PC,** each with the Mac's trackpad and with the PC's mouse: one file, several, a folder with subfolders and empty parts, a file over 4 GB; into a folder and onto the desktop. Also over the taskbar and on a display with another scaling. The log says how long taking over took ("came over the window after … ms"; the limit is 480 ms).
- **From other apps, on both machines:** a picture from a browser, a mail attachment, a file from an archive or a zip folder.
- **Into other apps on the PC:** a chat, an editor, a browser, an Office program; also after passing over another one, and with 100 MB or more.
- **Nothing happens** with a window or selected text at the edge, or when letting go early.
- **Cancelling:** Escape on either keyboard, in Explorer or Finder, in either Perry window, switching it off, quitting. No card, held button or partial file is left.
- **Errors:** network cut during a copy; a full or removed drive on the PC (Perry must say "Files not copied", not "Copied"); an administrator window under the pointer.
- **Letting go just as the card appears** when dragging back to the device in control: dropped or cancelled, nothing held.
- `Get-Content <file> -Stream Zone.Identifier` on a received file shows zone 3.

Known: with swapped mouse buttons on Windows the press reaches the card as a right click (`input-emulation` injects the physical left button); paths over 259 characters within a drag are left out.

Sound: [ADR 0010](decisions/0010-sound.md). Built on 2026-12-26 for both systems and all directions, and confirmed by the user on 2026-12-27 ("sounds work good"); the rarer cases below are open: "Share audio" on the Audio page of the settings window on each machine, off by default, and an output for the sound of each one there and in Perry's menu. To check on the machines:
- **Share audio, on both:** the Mac asks for System Audio Recording, and the question names Perry. After it was allowed, no "Problem" in the menu.
- **PC → Mac and Mac → PC,** only there and everywhere: music and a video are heard evenly for several minutes, and the picture fits the sound. "Only there" is silent where it comes from; the PC's speaker icon shows it as muted.
- **Chosen on the other machine:** the same, and both menus show it.
- **Both at once,** each heard on the other.
- **Back to normal** at both ends after: choosing the own output, turning sharing off at either end, quitting Perry, ending `perry.exe --media` in the Task Manager while the PC is muted, pulling the network.
- **While using the Mac's trackpad on the PC, and while files are copied:** no gaps, and the pointer is as smooth as without sound.
- **Another output** (headphones in and out) on either machine: the sound moves along, recorded and played.
- The PC locked, the Mac's lid closed and opened: the sound ends or goes on as expected, without noise.
- Both still go to sleep by themselves when nothing plays.
- The log of the app says once a minute how far behind it plays, and how many packets were late or lost.

Microphones: [ADR 0011](decisions/0011-microphones.md). Built on 2026-12-26 for both directions, and confirmed by the user on 2026-12-27; the rarer cases below are open. Each is offered on its own machine, on the Audio page or in the menu, to one device, and is only on while a program there listens. To check on the machines, with headphones:
- **Mac → PC:** offer it on the Mac, which asks for the microphone and names Perry; choose "Microphone (Steam Streaming Microphone)" in a program on the PC. The voice is clear, at the right pitch and without gaps for several minutes; the Mac's orange dot comes and goes with the program.
- **PC → Mac:** offer it on the PC, and choose "BlackHole 2ch" in a program on the Mac.
- **Both show it** while it is on, and "Don't use" at the other end and "No other device" here end it at once.
- **Off again** when the program stops, when the machine with the microphone is locked (and it stays off after unlocking until the program listens anew), and when the network is pulled.
- **In a call,** with the sound of the PC on the Mac at the same time.
- Another microphone (headset in and out) while it is on; BlackHole or Steam's speakers chosen as the output: the menu says why it does not work.

Camera, Mac → PC: [ADR 0013](decisions/0013-camera.md). Built on 2026-12-27 and reviewed twice (one blocking and three high findings in the first round, all fixed; the last one, sound threads that a paired device could pile up, was older). It is offered on the Mac, on the page Camera or in the menu, and programs on the PC find it as "Perry Camera". A test film went through the decoder, the pipe and the installed virtual camera into Chrome with 30 pictures a second at 720p and 29 at 1080p; the real camera was never on. To check on the machines:
- **Offer it on the Mac:** macOS asks for the camera and names Perry. Nothing is on yet: no green light.
- **On the PC,** in a browser, Discord and Zoom: "Perry Camera" can be chosen, the picture comes within about two seconds, moves evenly for several minutes and is not mirrored or squeezed. The green light of the Mac comes and goes with the program.
- **Both show it** while it is on. "Don't use" on the PC and "No other device" on the Mac end it at once.
- **In a call,** with the microphone and the sound of the PC on the Mac at the same time: no gaps in the sound, and the pointer is as smooth as before.
- **The Mac locked,** its lid closed, or the network pulled: the PC shows the still picture instead, and the light goes off. After a lock it stays off until the program starts the camera anew.
- **Another camera** (an iPhone, a USB one) while it is on, and a program on the Mac that uses the camera at the same time.
- The PC locked and unlocked during a call; the PC restarted with Perry at login.

- **Files**: src/{helpers.rs,files/}, sound-stream/, camera-stream/, perry-camera/, perry-microphone/, usb-microphone/, perry-tray/src/{media,helper,drag}/, peer-link/, file-transfer/, input-capture/src/hand.rs
**Own microphones and every direction:** [ADR 0015](decisions/0015-every-direction.md), asked for and built on 2026-12-29. Nothing of it has run with the installed drivers yet, only against stand-ins. The PC here has no camera, and there is no second PC or Mac.
- **Install the microphone on the Mac:** page Audio, "Install…". "Declined" is no error. Afterwards "Perry Microphone" can be chosen in a calling program, the microphone in System Settings is the one from before, and shared sound goes on. A program that listens to it turns on the microphone of the other device, and turns it off when it ends.
- **Install the microphone on the PC:** the same, stop calls and copying first (USB devices stop for a moment), then restart. The name is "Microphone (Perry Microphone)". Look which microphone Windows has chosen. End `perry --media` while a program records: the microphone goes and comes back once. Then the ignored test `perrys_own_microphone_passes_on_a_tone_without_a_fault`.
- **Remove** each of them again: BlackHole and Steam's take over.
- **A camera on the Mac:** allow OBS's camera extension in System Settings, offer the camera of another device, choose "OBS Virtual Camera". Colours and shape are right, the picture does not flicker, and the other camera goes off about 5 s after the program ends. Also start Perry while the program already uses the camera: a stop of up to 2 s after 1, 3 and 7 minutes, and maybe a brief flicker every 4 s, only this first time. The detailed log says whether `short stops are reported`, and how long it took until `the virtual camera was off`. With no program using it, the other camera never goes on, also right after Perry has started. OBS opened: Perry says that it has to be quit.
- **The camera of a PC** (needs one): the light only while a program on the other device uses it, unplugged and plugged in, used by another program, forbidden in Settings.
- **Two PCs:** sound, a microphone, a camera and files, with the firewall rule on one of them only: "Connect to other PCs" on the page General, which is gone afterwards.
- **Three devices:** a microphone and a camera shared with everyone and used by two at once.
- **"Stop using" and "Use"** for a microphone and a camera of the other device: off at once, off after a restart as well, and on again.

- **Status**: Active (dragging files, sound and microphones work in both directions; the rarer cases above are open; the camera, own microphones and the new directions are built and to be tested)

### [P1] Take over upstream's release of 2026-12-24

v0.12.0 (69 commits) merged on 2026-12-25; what it brought and where Perry differs is under "Upstream baseline" in `planning/TECHNICAL_DESIGN.md`. To check on the machines:
- **PC's mouse on the Mac:** movement (now without Windows' pointer speed and acceleration; `pointer_speed` makes up for it), clicks, double clicks, wheel, dragging a window and a file to the Mac.
- **Mac's trackpad on the PC:** as before, also scrolling and gestures.
- **Crossing** in both directions, at the corners too, and after connecting or removing a display.
- **Fullscreen apps on the PC:** whether control is still lost.
- F1 to F12 and the media keys on the Mac from the PC's keyboard.

- **Files**: input-capture/, input-emulation/, lan-mouse-ipc/, src/
- **Status**: Done (the user confirmed on 2026-12-25 that everything works; fullscreen apps were not mentioned)

### [P1] Device names, and finding a device again

Asked for 2026-12-16: names instead of addresses and codes, the same on both machines. Since 2026-12-26 they are the computers' real names. Then: find a device whose address has changed by its certificate, as the "2nd connector". The PC's firewall rule is bound to the Mac's address and would have to allow the local network instead; that needs the user.

- **Files**: src/{config,client,service,connect}.rs, lan-mouse-ipc, perry-tray/
- **Status**: Active

Finding a device again was built on 2026-12-26 ([ADR 0009](decisions/0009-finding-devices.md)): `src/search.rs`, `connect_any` in `src/connect.rs`, `ClientManager::set_found_ip`.

To check with the user on the real machines:
- Give one computer another address (or type a wrong one for it in the settings window of the other). Crossing the edge connects within about a second.
- The same the other way round.
- With the other computer switched off, crossing the edge behaves as before.

### [P1] Dragging is rough

Reported 2026-12-16, on the PC with the Mac's trackpad. macOS reports movement only every 16.7 ms while a button is held. Playing it out evenly 25 ms behind felt worse and was taken back. Now "Smoother dragging" (off by default, on the PC under Mouse & keyboard) moves each step in two halves 8 ms apart; the user is to compare. In the other direction, movement was lost and double click and drag did not select words; fixed in `input-emulation/src/pointer_track.rs`, to be tested.

Also fixed, to be tested on the PC: a drag could leave the PC's screen, and what was dragged was never let go there. With a button held the pointer now stays on its machine, as it always did on the Mac.

- **Files**: input-stream/, input-emulation/, input-capture/
- **Status**: Active

### [P1] Scrolling that cannot be stopped

Reported on 2026-12-27: the pages on both machines scroll and never stop. Most likely not Perry: one of the PC's keyboards reported Down Arrow as held, 30 times a second and without a release, also while Perry was stopped. While the PC controls the Mac, that key goes to the Mac, whose log shows a key that was still held at the end of both visits. The user has to check the keyboard.

Ruled out by a probe on the PC (build 26300.10251): the virtual touchpad. In a plain window, nothing scrolls after the lift, up to 4 m from the centre of the device, and no key events come from it.

Changed on the way: Windows capture finds the release of a key by its virtual key if it does not look like its press (`input-capture/src/keys.rs`), a key that went down before the pointer crossed is released on the PC as well, and the log names the kind of a key that was still held (modifier, arrow or page key, scroll lock), never which letter.

- **Files**: input-capture/src/{keys.rs,windows/event_thread.rs}, input-emulation/src/transform.rs
- **Status**: Waiting for the user to check the keyboard

### [P1] Install Perry on Windows like other apps

Asked for 2026-12-27: Perry ran from its build folder. `scripts/windows/setup.ps1` installs it for the user (Start menu, Settings > Apps with removal, launch at login, firewall rule for the local network), updates it and removes it, see [BUILD.md](reference/BUILD.md). Installed on the PC the same day.

To check: Perry in the Start menu; it starts at the next login; both directions still work. Removing it was not tried.

- **Files**: scripts/windows/setup.ps1
- **Status**: Done, confirmed by the user on 2026-12-27 (removing it was not tried)

### [P1] Caps Lock of the Mac on the PC

Reported 2026-12-27: Caps Lock on the Mac's keyboard did nothing on the PC. Two causes:

- macOS reports whether Caps Lock is on, not whether the key is held. That was sent as one press, and as the release only with the next press, so every second press did nothing. Now each one is sent as a press and a release.
- An app on the Mac (Hyperkey, through the key mapping of `hidutil`) turns Caps Lock into the left Command key, and the PC got that one. The user wants the normal Caps Lock on the PC, so the keyboard itself is asked whether its Caps Lock is down (`input-capture/src/macos/caps_lock.rs`, about 5 us for each key). What is chosen in the system settings (modifier keys) is left alone.

To check: Caps Lock switches on the PC with every press, also right after crossing; the left Command key still works there; on the Mac, Hyperkey works as before.

- **Files**: input-capture/src/macos.rs, input-capture/src/macos/caps_lock.rs
- **Status**: Being tested

### [P1] No hovering on the machine that the pointer left

Asked for 2026-12-27: after the pointer has crossed, the app that it left still took it for hovering. Perry keeps every movement from the programs there, so none of them was told. Now the app puts a window that cannot be seen below the pointer for as long as it is away (`perry-tray/src/cover/`), and the system tells the program that the pointer has left. It waits while a mouse button is held, so that it does not come between a file and where it is dropped.

Measured on the Mac: a program is told within 12 to 26 ms, also while all movements are held back, and nothing has to be injected.

On the Mac, the first version (`1a78576`) was not enough either. The window was 160 points wide, but the system moves the pointer before Perry gets to see a movement and puts it back at the edge. So every fast movement on the way over the other computer carried it onto the app for a moment, which was told each time that the pointer came and left (20 times in 160 ms in a test with movements like those of the trackpad). Now the window covers all screens, and the app is told nothing.

That does not help with programs that ask the system where the pointer is. An app that opens around the notch stayed open when the pointer had crossed there, because it was left at the top edge (reproduced: it closes 0.8 s after the pointer is elsewhere, also without an event). So the pointer now waits in the middle of the screen, 100 ms after crossing, when the window is there; it returns to the edge before it is shown again, and while a mouse button is held. The first version of this (`46d4bc0`, on the Mac for ten minutes) made the pointer jump back and forth between the computers about 115 times in 27 s: the system adds the way that the pointer is moved to the next movement of the mouse (measured, 2 of 3 times), so the PC got a movement of 555 points, and the Mac took the way back for a push against the edge. The way is now taken out of that movement. Without the app (only the service), the program in the middle is the one that takes it for hovering.

On the PC, ordinary programs are told in 25 to 32 ms (`told_that_the_pointer_left`, run by hand), but the first version (`1a78576`) did not help: the Mac is below, so the pointer always ends up on the taskbar, and that of Windows 11 stays hovered with an open preview. It lets go only when the pointer moves on the window, at least 50 ms after that was shown (compared pixel by pixel: 0 of 2 without, 2 of 2 with it; a movement right away does nothing). So the pointer is moved by 3 pixels and back, marked like the movements of the file helper.

To check on both machines: a button of the taskbar and its preview, a link or a button at the edge lose their highlight after crossing; a tooltip closes; nothing lights up on the Mac during fast movements on the PC; clicks right after coming back reach the app; dragging files still works in both directions.

- **Files**: perry-tray/src/{cover/,app.rs}, input-capture/src/macos.rs
- **Status**: Done, confirmed by the user on 2026-12-27

### [P1] Media and volume keys on the computer in control

Asked for 2026-12-29: F7 to F12 of the Mac's keyboard (previous, play, next, mute, quieter, louder) act on the PC while the pointer is there, and the same the other way round. A Mac reports them as "system defined" events, which have an event tap of their own (`input-capture/src/macos/media_keys.rs`), and are posted as such on a Mac. The keys for the brightness and the other functions stay with the Mac.

To check on the machines: each of the six keys from the Mac on the PC, and that the Mac does nothing then; the volume while the key is held; the same keys on the Mac when the pointer is back; media keys of a PC keyboard on the Mac.

Known: the volume keys change the volume of the computer in control, also when its sound is played on the other one ("Sound" in the menu). A PC whose sound is only played on the Mac is muted by Perry, and "louder" turns its own speakers on again.

- **Files**: input-event/src/media.rs, input-capture/src/macos/media_keys.rs, input-capture/src/windows/event_thread.rs, input-emulation/src/{macos,windows}.rs
- **Status**: Being tested

### [P1] Symbols, two lines and moving texts in the menu

Asked for 2026-12-29: the menu is too wide with a long device name. Design: ADR 0005, decision 10.

Seen on the Mac in a test menu, light and dark: symbols, two lines, a moving name, highlighting, the submenu. To check on both machines: the menu with the real names; a click on the status opens the settings window; on Windows the symbols in light and dark, and a long name in "Sound".

- **Files**: perry-tray/src/{menu,menu_text,tray,app,platform}.rs, perry-tray/src/look/
- **Status**: Being tested

### [P1] Three or more devices, in a grid without an end

Asked for 2026-12-29: MacBook, desktop, and another desktop to the right of that. The plus with four places could not show it. Design: [ADR 0014](decisions/0014-arrangement.md).

Tested without machines: the grid, the ways between the devices, taking over an arrangement (also over a connection that loses packets), the config file. The crossing from the second to the third computer follows from the code and has not been tried, for want of a third one.

To check on the two machines: they stand as before after the update; after dragging one to another side on either of them, the other one shows it too and the pointer crosses there in both directions. With a third one: MacBook → desktop → second desktop and back with mouse, keys, scrolling and media keys; both desktops ask once whether to allow each other; nothing stays pressed when the pointer goes on with a key held.

- **Files**: lan-mouse-ipc/src/layout.rs, src/{shared_layout,service,client,config}.rs, src/settings_sync/, perry-tray/src/window/
- **Status**: Being tested

### [P1] A short menu, and settings with an order

Asked for 2026-12-29: the menu was still too full, and the settings repeated it without an order. Design: [ADR 0005](decisions/0005-menu-and-settings-window.md), item 9.

To check on both machines: put the other device at another side, by a click and by dragging, and cross over there; the choice under "Sound" in the menu; the dropdowns under Audio & camera; that a microphone or camera that is on can be stopped from the menu.

- **Files**: perry-tray/src/{menu,app,control}.rs, perry-tray/src/window/
- **Status**: Being tested

### [P1] Everything in the clipboard, in both directions

Asked for 2026-12-26: "make everything in clipboard transferrable. files, images, etc." Design: [ADR 0012](decisions/0012-clipboard-everything.md).

To check on the machines, in both directions: an image from a browser and a screenshot; formatted text into a word processor, and the same copy into a plain text field; a text of more than 1 MB; one file, several files and a folder; files of more than 300 MB, which are only fetched when they are pasted; copying something else while files are on their way; copying on one device right after the other; what is received is not listed under Win+V; the switch off at either end; dragging off and the clipboard on, and the other way round. On the Mac see whether something asks for large files right after they are copied, without anybody pasting them (the log says "the files are pasted, so they are copied now").

- **Files**: file-transfer/, clipboard-sync/, perry-tray/src/drag/{clip,engine,macos,windows}/, perry-tray/src/{files_host,app}.rs
- **Context**: Only plain text of up to 1 MB was shared so far.
- **Status**: Active (built and unit-tested 2026-12-26)

### [P1] Clipboard text in both directions

Asked for 2026-12-15. Design: [ADR 0004](decisions/0004-clipboard-text.md).

To check on the machines: copy and paste in both directions, also several lines (line breaks in Notepad) and a long text while typing; the question of macOS names Perry, comes at most once per copy, and "Always Allow" stops it; with access denied the menu offers the setting and its link opens the right pane; switching off and on. On Windows check the writing first: `clipboard-win` opens the clipboard without a window, which Microsoft documents as a possible failure.

The user confirmed on 2026-12-15 that it works in both directions. Passwords that the password manager does not mark do arrive, which is fine for them as long as nothing leaks. Since then received text is kept out of the Windows clipboard history, the cloud clipboard and Universal Clipboard; to check: text copied on the Mac is not listed under Win+V.

Known and accepted: switching sharing off and on again within a moment can be missed while macOS shows its question; switching the receiving side off and on during a transfer loses that text.

- **Files**: clipboard-sync/, src/clipboard.rs, src/{connect,listen,emulation,service,config}.rs, perry-tray/
- **Status**: Active (built and reviewed on 2026-12-15, to be tested on both machines)

### [P1] Input stops while a UAC prompt is on the PC's screen

Reported 2026-12-15. Windows shows the prompt on the secure desktop and refuses `SendInput` from a normal process. Fix: the optional service `perry-input-helper`, see [ADR 0002](decisions/0002-windows-input-helper.md), which also has the PC checklist. Built and installed on the PC on 2026-12-15 (`f5903ce`): its tests pass there, the service runs, the agent starts in the user's session and `status` finds its pipe owned by SYSTEM. The daemon's log shows that Windows reports refused input, which the default routing relies on. The user confirmed that UAC prompts work from the Mac.

The menu item "Allow input on UAC prompts" (installs and removes the helper after a confirmation) is written and reviewed, and compile-checked for Windows on the Mac. To check on the PC: it shows as ticked while the helper is installed; removing and installing work; the Windows prompt comes to the front and not only as a flashing taskbar icon; declining it shows no error and enables the item again; no console window flashes.

Also check on the PC that `dumpbin /loadconfig` on the built helper shows the dependent load flag `0800`.

Reviewed 2026-12-15 by Codex and, for security, Fable. Fixed: the agent could not have started (handles cannot be inherited across sessions), `install` now waits for the agent, low-integrity programs could block the pipe, and the stated risk was too narrow. For A3: install Perry under Program Files rather than `%LOCALAPPDATA%\Programs\Perry`, because the menu item runs the helper next to `perry.exe` as administrator and any program of the user could swap it there; check the rights of an existing `C:\Program Files\Perry`; and consider access control on port 5252.

- **Files**: perry-input-helper/, input-emulation/src/windows.rs
- **Context**: UAC prompts have to be answered with the PC's own mouse until then.
- **Status**: Active (the helper works; the menu item and the rest of the PC checklist are to be tested on the PC)

### [P1] Trackpad scrolling feels bad on the PC

Reported 2026-12-15 (Mac trackpad, all apps): wrong speed and slow to react. The Mac sends whole points, and the Windows backend passed them on as wheel units (120 = one notch). At the PC's settings (3 lines per notch, 100% scaling) that is 0.83 pixels per point in a Chromium browser and less in most other apps.

Changed: points are converted (1 point = 1.2 units = 1 pixel in a Chromium browser), the fractions this creates are carried over, and `[incoming]` has `scroll_speed`, applied on save. The right value is the user's to find on the PC.

Probably not solved by this: the late start. Apps that animate every wheel event (Chromium's smooth scrolling) lag behind the fingers. Real touchpads avoid that by bypassing wheel events; no documented Windows API for injecting touchpad input was found. An attempt to record the wheel events on the PC caught nothing, because the Mac was not controlling it at the time.

- **Files**: input-emulation/src/scroll.rs, transform.rs, windows.rs, src/config.rs
- **Context**: Daily usability.
- **Status**: Active (waiting for the PC build and the user's tuning)

### [P2] Follow-up: edge flapping while the other machine is unreachable or unapproved

While no connection exists, pushing against the edge enters and leaves the client on every mouse move (135 times in the first pairing), so the log fills up and the menu bar icon flickers between idle and active. Report `Controlling` only after the peer acknowledged, and wait briefly before retrying the edge.

- **Files**: src/capture.rs, src/service.rs
- **Context**: Seen in the Mac's log during the first pairing. Cosmetic; it stops once connected.
- **Status**: Active (not scheduled)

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
- **Status**: Done 2026-12-15 except #562 (reconnect), which stays for Phase 4. The user asked for the fixes; #533 was adapted, #572 ported, #549 (hook thread startup) added, and #523 and #516 solved with our own design. Runtime checks on the PC are in the handoff list above.

## Phase 1: Remap and scroll inversion

### [P0] 1.1 Receiver-side modifier remap and scroll inversion

`[incoming.default]` and `[incoming."<fingerprint>"]` in `config.toml`, applied in `InputEmulation` (`input-emulation/src/transform.rs`), with held keys and mouse buttons released on leave, disconnect, settings change and shutdown. Usage is in `docs/reference/BUILD.md`.

- **Files**: input-emulation/src/{transform,lib}.rs, src/{config,emulation,service}.rs
- **Context**: Mac Cmd should act as Ctrl on the PC.
- **Status**: Active (built and unit-tested 2026-12-15; needs the PC checks in the handoff list)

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
