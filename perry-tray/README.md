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

Launched from a terminal, macOS attributes the Accessibility and Input Monitoring
permissions to that terminal, not to Perry.

## Behavior

- A daemon that is already running is adopted: it is never stopped or restarted
  by the tray. If it goes away, the tray starts its own.
- A spawned daemon is restarted when it exits (1 s, doubling to 30 s) and stopped
  on Quit: SIGINT then SIGKILL after 3 s on macOS, kill on Windows.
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

## Code

`src/lib.rs` holds the UI-free, unit-tested parts (`state`, `menu`, `paths`,
`backoff`, `icon`). The binary adds the `tao` event loop (`app`), the IPC
connection, reader and writer threads (`ipc`), the child process (`supervisor`),
the single-instance guard (`instance`), native menu items (`tray`) and per-OS
calls (`platform`).

The menu is updated in place while its items stay the same, and replaced only
when they change. On Windows a replacement waits until the popup is closed.

## Not done yet

See `docs/decisions/0001-app-shell.md` (hooks are marked `TODO(A2)` / `TODO(A3)`):

- macOS: app bundle and signing, permission checks and prompts, launch at login.
- Windows: Job Object for the child, `Run` key, icon resource, custom dialog
  button labels, zip.
