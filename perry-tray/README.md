# perry-tray

The `perry` binary: a menu bar (macOS) / notification-area (Windows) app that runs
an unmodified `lan-mouse daemon` and drives it over `lan-mouse-ipc`. macOS and
Windows only; on other targets it builds to a stub that exits with an error.

## Build and run from the repo

No GTK is needed.

```sh
cargo build --no-default-features      # the daemon: target/debug/lan-mouse
cargo build -p perry-tray              # target/debug/perry
PERRY_LAN_MOUSE_BIN="$PWD/target/debug/lan-mouse" target/debug/perry
```

```sh
cargo test -p perry-tray
cargo clippy -p perry-tray --all-targets -- -D warnings
```

| Variable | Effect |
|---|---|
| `PERRY_LAN_MOUSE_BIN` | daemon binary to spawn; default is `lan-mouse[.exe]` next to `perry` |
| `PERRY_LOG_LEVEL` | tray log level, default `info` |
| `LAN_MOUSE_LOG_LEVEL` | daemon log level (inherited by the child); wins over "Detailed logs" |
| `XDG_CONFIG_HOME` | macOS: config directory of the spawned daemon, e.g. a temp dir for testing |

Logs (`perry.log`, `lan-mouse.log`) are appended in `~/Library/Logs/Perry/` or
`%LOCALAPPDATA%\Perry\logs\`. Once a file is larger than 5 MB, its content is moved to
`perry.old.log` or `lan-mouse.old.log` (the one before is overwritten) and the file is
emptied in place, so the daemon and the window go on writing to it. A line written at that
very instant can be lost.

"Detailed logs" sets `LAN_MOUSE_LOG_LEVEL` for the daemon to `debug` for Perry's own crates,
never to `trace`, where typed keys appear.

The app remembers three things itself, "stopped by the user", "detailed logs" and "drag files
between devices", in `~/Library/Application Support/Perry/settings.json` or
`%LOCALAPPDATA%\Perry\settings.json`. If the file is missing or damaged, the daemon runs, without
detailed logs, and no files are dragged.

For real use on macOS, start `/Applications/Perry.app` from Finder or with
`open`. Do not run `Perry.app/Contents/MacOS/perry` (or `lan-mouse`) directly from
a terminal: macOS then attributes the permissions to that terminal, not to Perry.
The commands above are for development only, and may show permission dialogs for
the terminal.

## Menu

The same on both systems, from one model (`src/menu.rs`); see
[ADR 0005](../docs/decisions/0005-menu-and-settings-window.md):

- One status line: "Controlling …", "Connected to …", "Not connected to …", or what is wrong.
  The daemon does not report when its own connections begin or end, so it is asked for the
  device list every 5 s. A click opens the page of the settings window that has more about it.
- When needed: the last problem, missing permissions, "Relaunch Perry", access to the
  clipboard, "Approve new device …", and "Try again" for a daemon Perry cannot restart.
- While a microphone or camera is used: which, by whom, and "Stop sharing …".
- With several devices, or one that is off: a switch per device, by its name
  ([ADR 0006](../docs/decisions/0006-device-names.md)). Without a device: "Set up a device…".
- "Sound": where the sound of all devices is played, while audio is shared.
- "Settings…", "Start" or "Stop" (neither for a daemon Perry did not start), "Quit Perry".
  "Restart" and "Logs…" only while something is wrong.

Each entry has a symbol, and none makes the menu wider than 190 points. A longer text gets two
lines, and its second line moves sideways while the menu is open if that is not enough
(`src/menu_text.rs`, `src/look/`). Entries of Windows have one line only: there a long text
becomes two entries with the same action, and one with a check mark or a submenu moves by whole
characters. The symbols are those of the system: SF Symbols, and the icon font of Windows, which
can be looked at on Windows with

```sh
PERRY_SHOTS=<dir> cargo test -p perry-tray symbol_shots -- --ignored
```

Everything else is in the settings window. A setting is in one of the two, not in both; only
the sound is, as one choice for all here and for each device there.

## Settings window

`perry --window`, a process of its own that the app starts and that talks to it over its
stdin and stdout (`src/control.rs`). `src/window_host.rs` is the app's side. There is one
window at most. It is told the status first and after every change. If it does not read, only
the latest status is kept for it. On Quit its input is closed, and it is killed if it has not
ended after 1 s. Its stderr goes to `perry.log`.

- **Devices**: a grid without an end in which this computer and all others are dragged to where
  they stand (`src/window/view/arrange.rs`, ADR 0014). A click on an empty cell beside them
  chooses the device for it; two devices change places. Below is what belongs to the selected one.
- **Audio & camera**: a row per device and one choice in it. What only the other computer can
  decide is said, without a control.
- **Mouse & keyboard**: how this computer reacts while it is controlled.
- **General**: clipboard and files, startup, what is installed in Windows, restart, logs.

## Behavior

- "Stop" is the user's and lasts until "Start" or "Restart", also when Perry is started
  again. It is independent of the stop for a missing permission: a grant does not start what
  the user stopped. After Accessibility was revoked during the run, the daemon is held
  and "Start" starts nothing until it is granted again (at launch, a daemon is started
  without it).
- Reclaimed (macOS only): exactly the daemon a Perry of this user launched and
  did not see exit, for example after a force quit. Perry records each launch (pid,
  process start time, executable) in
  `~/Library/Application Support/Perry/daemon.record`; the process serving the
  IPC socket must match all three, and the executable must be the daemon binary
  this Perry spawns. It is stopped (SIGINT, SIGKILL after 3 s; the three are
  checked again before each signal) and replaced by a supervised child.
  Accepted limitation: macOS has no pidfd, so if the orphan exits and its PID is
  reused between that check and the signal, the new process is signalled. PIDs are
  allocated sequentially, so this needs a full PID wraparound within
  microseconds. The proper fix is a `Shutdown` request over IPC (follow-up).
- Any other running daemon is adopted: one started by hand, even from Perry's own
  binary, one with no matching record, or one that cannot be identified. It is
  never signalled, stopped or restarted by the tray. If it goes away, the tray
  starts its own, unless the user had stopped that.
- On Windows the daemon is in a Job Object that Windows closes with Perry, so it also ends
  when Perry crashes. Programs started by its enter and leave hooks are not in the job.
- A spawned daemon is restarted when it exits (1 s, doubling to 30 s) and stopped
  on Quit: SIGINT then SIGKILL after 3 s on macOS, kill on Windows. A revoked
  Accessibility grant kills it at once, also while Quit is waiting for it.
- Only one `perry` runs per user: a second one logs "already running" and exits 0
  (macOS: `flock` on `~/Library/Application Support/Perry/perry.lock`; Windows:
  the mutex `Global\io.github.notsonata.perry`).
- Only "Allow" (Windows: "Yes") in the approval dialog authorizes; it is not the
  default button. "Ignore"/"No", "Cancel" or closing the dialog hides that
  device until Perry restarts. The dialog shows its whole fingerprint, called "security code".
- An "Allow" given after the daemon connection changed is dropped; the peer
  retries and the entry comes back.
- A config file that is edited into something invalid is ignored: the daemon keeps its
  settings, copies the file to `config.toml.bak` and reports the mistake as the last
  problem. The next change made in Perry replaces the file. The daemon writes it through a
  temporary file in the same folder and keeps its permissions (on Windows, those of the
  folder apply) and a link's target. A write-protected file is never replaced.
- "Open config file" in the window shows the daemon's default config. An adopted daemon started
  with `--config` uses a different file.

## macOS permissions

Perry checks the grants of its own process, which also cover the daemon it spawns.

- At startup, if Accessibility is missing, macOS is asked to prompt for it and
  nothing else. Once it is granted (at startup or later), Perry also registers for
  Input Monitoring and Post Event access. If that adds a grant, a spawned daemon
  is restarted once more.
- The grants are polled every 2 s, on a thread that only checks them and holds or
  reloads the daemon; prompts and registrations run on separate one-shot threads.
  If the polling thread cannot be started, the spawned daemon is stopped and the
  menu says why.
- While a grant is missing, the status line says "Perry needs …" instead of what the
  daemon reports (without Accessibility it falls back to a dummy emulation backend
  and still says "Enabled"). "Allow Accessibility…" or "Allow Input Monitoring…"
  opens the matching pane in System Settings.
- On a grant, a spawned daemon is restarted. An adopted one is asked to re-enable
  capture and emulation.
- An adopted daemon may run the dummy backend, and the tray cannot tell. The menu says
  that it was started elsewhere and to quit it if this Mac cannot be controlled; Perry
  then starts its own.
- At startup a daemon is spawned even without Accessibility (it cannot create an
  event tap then). If Accessibility is revoked later, a spawned daemon is killed
  at once (a live event tap can wedge input), straight from the polling thread,
  and none is started until it is granted again. An adopted daemon cannot be
  stopped; the menu says to stop it yourself.
- "Relaunch Perry" (app bundle only) appears while a grant is missing or capture
  or emulation is disabled, for a grant that the running app does not pick up.

## Icon

The platypus from `design/icons/platypus/`, drawn in `src/icon.rs` (one
polygon, antialiased by supersampling; no image files). It changes only when its
state does, and the tooltip says the same in words. The app icon of `Perry.app`
(`AppIcon.icns`) is made by `scripts/macos/build-app.sh` from `app-icon-1024.png`.

| State | Tooltip | macOS template (36 px) | Windows (32 px) |
|---|---|---|---|
| idle | `Perry` | outline | bone body, ink contour |
| active | `Perry: controlling the other computer` | solid | ink body, bone contour |
| needs attention | `Perry: needs attention` | outline and "!" | idle plus a "!" badge |
| stopped | `Perry: stopped` | faded outline | faded idle |

- **Active:** this computer's keyboard and mouse are controlling the other one.
  The daemon sends `FrontendEvent::Controlling(bool)` when capture enters or leaves
  a client, when capture is disabled, and when a frontend syncs. The tray forgets
  it when the daemon connection is lost.
- **Needs attention** (wins over active): a macOS permission is missing; the
  daemon exited, could not be spawned or is held after a revoke; or, once it has
  lasted 5 s, the daemon is unreachable or capture or emulation is disabled. The
  5 s keep the icon calm while the daemon starts or restarts, for example after a
  permission grant. The menu's status line says "starting" for as long.
- **Stopped** by the user: nothing else matters then, not even a missing permission.

## Launch at login

macOS registers the app itself with `SMAppService`. It is not offered
outside an app bundle, such as for `target/debug/perry`. macOS may want the user to
allow it in the Login Items settings. On Windows it is the value `Perry` of
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, and counts as enabled only if it
starts this very `perry.exe`. Switching Perry off in Task Manager is not noticed. The state
is read again every 10 s. The switch is in the window.

## Settings window

`perry --window` is the settings window, a process of its own that the app starts
(ADR 0005). It talks to the app in lines of JSON on stdin and stdout
(`src/control.rs`) and ends when stdin does; its log goes to stderr. The code is in
`src/window/`: `model.rs` decides, `view/` draws, `mod.rs` connects. It is tested
without showing a window. To look at all pages as pictures:

```sh
PERRY_SHOTS=<dir> cargo test -p perry-tray window_shots -- --ignored
PERRY_SHOTS=<dir> cargo test -p perry-tray arrangement_shots -- --ignored   # up to six devices
```

## Files

`perry --files` is the helper for dragging files between devices (ADR 0008), a process of its
own that the app runs while "Drag files between devices" is on, and starts again if it crashes.
The switch is on the General page, off by default, and neither synced nor offered to other
programs. The helper talks to the app over stdin and stdout, as the window does, to the service
over `lan-mouse-ipc`, and to the helpers of the other devices over `peer-link`. Its log goes to
stderr, which is the app's log, without names or paths of files. It has a part for macOS and one
for Windows; on other systems the switch is hidden (`FILES_AVAILABLE`). The Windows part has not
been tried on real hardware yet. The code is in `src/drag/`, and the app's side of it in
`src/files_host.rs`:

| File | |
|---|---|
| `flow.rs` | decides what happens to a drag on both sides, and its time limits (pure) |
| `catch.rs` | how a drag is taken over at the edge (pure) |
| `engine.rs` | carries it out, and copies the files |
| `link.rs`, `service.rs` | connections to the other helpers and to the service |
| `transfers.rs` | the list of what is and was copied, for the window |
| `contents.rs` | what is in the items and reading it, for a system that asks for that itself (pure) |
| `system.rs` | what is needed from the system; `macos/` and `windows/` have it |
| `tests.rs` | two helpers that copy files over 127.0.0.1, with a made-up system |

After the drop, the contents go one of two ways. On macOS the target names a place for each item,
and the engine writes it there. On Windows the target gets the names and sizes of everything in
the items, reads the files as streams and writes them itself. It gets an error if a copy is
cancelled or the connection is lost, never a file that is too short. Files whose path within the
drag is longer than 259 characters cannot be described there; they count as missing.

On Windows, only files that exist are taken over, not those that a program only promises, such as
an attachment. Drags of programs that run as administrator, and drags over their windows, are left
alone. If a window of the helper cannot be hidden, the helper ends, and the app starts a new one.

No test shows a window or injects input. Those in `src/drag/windows/` ask for the data of a drag
directly, without a drag, and only run on Windows. To look at the card as a picture (on Windows,
set the variable with `$env:PERRY_SHOTS="<dir>"` first):

```sh
PERRY_SHOTS=<dir> cargo test -p perry-tray card_shots -- --ignored
```

To try by hand, with the switch on for both devices:

- Drag one file, several, and a folder to the other device, and drop them in Finder: they appear
  at once, show a progress and are complete afterwards. The same in the other direction, where
  Explorer shows its own progress, and on the desktop.
- Hold a window, selected text and a picture from a browser at the edge: nothing happens.
- Let go at the edge while it is being taken over: nothing is moved or copied.
- Escape on either keyboard while dragging: the card is gone, nothing is copied, no button is held.
- Cancel a large file in Finder or Explorer, and in the window of either device: nothing is left of it.
- Turn the switch off, and quit Perry, while something is copied and while something is dragged.

## Code

`src/lib.rs` holds the UI-free, unit-tested parts (`state`, `menu`, `menu_text`, `paths`,
`permissions`, `orphan`, `backoff`, `icon`, `control`, `settings`, `run_value`). The binary adds the `tao` event loop (`app`), the IPC
connection, reader and writer threads (`ipc`), the child process (`supervisor`),
the processes of the settings window and of the helper for files (`window_host`, `files_host`,
`child`), the single-instance guard (`instance`),
native menu items (`tray`), their symbols and long texts (`look`), launch at login (`autostart`), the logs and their size
(`logging`), small files (`files`), per-OS calls (`platform`), the macOS privacy, process and
relaunch calls (`macos/`), and the Job Object, `Run` key and UAC helper calls (`windows/`).

The menu is updated in place while its items stay the same, and replaced only
when they change. On Windows a replacement waits until the popup is closed.

## Not done yet

See `docs/decisions/0001-app-shell.md`:

- macOS: app bundle and signing. The permission and launch-at-login behavior above
  has not been verified on real hardware yet.
- Windows: icon resource for the exe, custom dialog button labels, zip. The Job Object
  and the `Run` key have not been verified on real hardware yet.
