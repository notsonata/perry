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
| `LAN_MOUSE_LOG_LEVEL` | daemon log level (inherited by the child) |
| `XDG_CONFIG_HOME` | macOS: config directory of the spawned daemon, e.g. a temp dir for testing |

Logs (`perry.log`, `lan-mouse.log`) are appended in `~/Library/Logs/Perry/` or
`%LOCALAPPDATA%\Perry\logs\`.

For real use on macOS, start `/Applications/Perry.app` from Finder or with
`open`. Do not run `Perry.app/Contents/MacOS/perry` (or `lan-mouse`) directly from
a terminal: macOS then attributes the permissions to that terminal, not to Perry.
The commands above are for development only, and may show permission dialogs for
the terminal.

## Behavior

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
  starts its own.
- A spawned daemon is restarted when it exits (1 s, doubling to 30 s) and stopped
  on Quit: SIGINT then SIGKILL after 3 s on macOS, kill on Windows. A revoked
  Accessibility grant kills it at once, also while Quit is waiting for it.
- Only one `perry` runs per user: a second one logs "already running" and exits 0
  (macOS: `flock` on `~/Library/Application Support/Perry/perry.lock`; Windows:
  the mutex `Local\io.github.notsonata.perry`).
- Only "Allow" (Windows: "Yes") in the approval dialog authorizes; it is not the
  default button. "Ignore"/"No", "Cancel" or closing the dialog hides that
  fingerprint until Perry restarts.
- An "Allow" given after the daemon connection changed is dropped; the peer
  retries and the entry comes back.
- "Open config file" shows the daemon's default config. An adopted daemon started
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
- While a grant is missing, the status lines say "needs …" instead of what the
  daemon reports (without Accessibility it falls back to a dummy emulation backend
  and still says "Enabled"). "Grant Accessibility…" or "Grant Input Monitoring…"
  opens the matching pane in System Settings.
- On a grant, a spawned daemon is restarted. An adopted one is asked to re-enable
  capture and emulation.
- While a daemon is adopted, the menu never says emulation is "Enabled": it may
  run the dummy backend, and the tray cannot tell. It says the Lan Mouse service
  needs a restart instead; stop that service and Perry starts its own.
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

- **Active:** this computer's keyboard and mouse are controlling the other one.
  The daemon sends `FrontendEvent::Controlling(bool)` when capture enters or leaves
  a client, when capture is disabled, and when a frontend syncs. The tray forgets
  it when the daemon connection is lost.
- **Needs attention** (wins over active): a macOS permission is missing; the
  daemon exited, could not be spawned or is held after a revoke; or, once it has
  lasted 5 s, the daemon is unreachable or capture or emulation is disabled. The
  5 s keep the icon calm while the daemon starts or restarts, for example after a
  permission grant.

## Launch at login

macOS registers the app itself with `SMAppService`. The check item is hidden
outside an app bundle, such as for `target/debug/perry`. If macOS wants the user
to allow it, the item is checked and reads "Launch at login (needs approval)",
and the menu offers "Open Login Items settings…"; clicking the item takes the
registration back. The state is read again every 10 s. On Windows the item is
hidden until the `Run` key is implemented.

## Code

`src/lib.rs` holds the UI-free, unit-tested parts (`state`, `menu`, `paths`,
`permissions`, `orphan`, `backoff`, `icon`). The binary adds the `tao` event loop (`app`), the IPC
connection, reader and writer threads (`ipc`), the child process (`supervisor`),
the single-instance guard (`instance`), native menu items (`tray`), launch at
login (`autostart`), per-OS calls (`platform`), the macOS privacy, process and
relaunch calls (`macos/`) and the Windows stubs (`windows/`).

The menu is updated in place while its items stay the same, and replaced only
when they change. On Windows a replacement waits until the popup is closed.

## Not done yet

See `docs/decisions/0001-app-shell.md` (hooks are marked `TODO(A3)`):

- macOS: app bundle and signing. The permission and launch-at-login behavior above
  has not been verified on real hardware yet.
- Windows: Job Object for the child, `Run` key, icon resource for the exe, custom
  dialog button labels, zip.
