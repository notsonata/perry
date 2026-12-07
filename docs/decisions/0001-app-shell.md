# ADR 0001: App shell (menu bar / notification-area app)

- **Status:** Accepted (2026-12-07). Unit A0 is a gate that may revise the macOS parts.
- **Context:** The user decided Perry runs as an app on both machines, never from a terminal. It needs a simple dropdown, plus a bigger window only if needed. Upstream's GUI is GTK, which is heavy on Windows. A terminal launch gives the macOS permissions to the terminal instead of the app.
- **Source:** advisor consult (Claude Fable 5.2), checked against the code at `69958c6`.

## Decision

1. **A separate tray binary.** New workspace crate `perry-tray` builds the `perry` binary. It ships next to an unmodified `lan-mouse` (daemon + CLI) and talks to it over `lan-mouse-ipc`, using the blocking client (`try_connect`, `FrontendEventReader::next_event`) on a reader thread. No `tray` feature in the root crate: that would edit `src/main.rs` and the feature table, the files most likely to conflict on rebase, and would make one Windows exe both a GUI-subsystem app and a console CLI. `perry-tray`'s dependencies are target-gated to macOS and Windows, so upstream's Linux `--workspace` builds do not pull in GTK through `tray-icon`.
2. **Toolkit.**
   - `tray-icon` + `muda` for the icon and dropdown.
   - `tao` for the event loop, with the Accessory activation policy on macOS.
   - `rfd` for message dialogs.
   - No tokio in the tray. The window is deferred; if one is needed later, it is a separate small `eframe` process.
   - Rejected: Tauri v2 (webview, WebView2 and an asset pipeline for a dropdown) and hand-written per-OS code (two implementations; upstream's `macos_status_item.rs` is tied to glib).
3. **Process model.**
   - The tray spawns `lan-mouse daemon` from its own directory, or attaches if `is_service_running()`.
   - It restarts the child with backoff and sends the child's stderr to a log file ("Open logs").
   - On Quit it stops only a child it spawned.
   - On Windows the child runs with `CREATE_NO_WINDOW` inside a kill-on-close Job Object.
   - In-process was rejected: the release profile sets `panic = "abort"`, so a service panic would take the menu down. A child can also be restarted after a permission grant.
4. **Menu (MVP).**
   - Status (daemon, capture, emulation, and on macOS "needs Accessibility" from the app's own check).
   - One entry per peer with an activate check and a position submenu.
   - "Copy this device's fingerprint".
   - "Approve <fingerprint>…" on `ConnectionAttempt`: an Allow/Ignore dialog that sends `AuthorizeKey`, deduplicated per fingerprint.
   - "Open config file", "Open logs", "Launch at login", "Quit".
   - The peer address is typed once in `config.toml`. A small "Add peer" window is the first addition if that proves annoying.
   - The menu is rebuilt from IPC events and never caches client handles, because a config reload recreates every client.
5. **macOS.**
   - Bundle built by a script (two binaries, an `Info.plist` with `LSUIElement`, an icon), signed with a stable identity so permission grants survive rebuilds. A self-signed code-signing certificate is the default; ad-hoc signing changes identity on every build.
   - The bundle identifier is not upstream's `de.feschber.LanMouse`.
   - Permission checks and prompts are ported from `lan-mouse-gtk/src/macos_privacy.rs`. A revoke kills the child immediately.
   - Launch at login through SMAppService, with a LaunchAgent fallback.
   - Install to `/Applications/Perry.app` and always launch through Finder or `open`.
6. **Windows.**
   - GUI-subsystem `perry.exe` plus console `lan-mouse.exe` in `%LOCALAPPDATA%\Programs\Perry\`, zipped, with no installer for now.
   - Launch at login through an `HKCU\...\Run` value.
   - A single-instance guard.

## Consequences

- `config.toml` is machine-managed: every mutating IPC request makes the daemon rewrite it (`src/service.rs` → `Config::write_back`), dropping comments and unknown keys. Perry's future config sections must be real struct fields.
- Windows IPC stays upstream's unauthenticated TCP on `127.0.0.1:5252`, and only one daemon can run per machine.
- There is no IPC shutdown request, so a daemon the tray did not spawn can be adopted but not stopped. A one-variant `FrontendRequest::Shutdown` is a possible later hook.
- Packaging and launch at login move out of Phase 4 into the app-shell phase.
- Unverified until unit A0:
  - whether a child in the bundle is attributed to the app for permissions;
  - whether a grant survives a rebuild with the self-signed identity;
  - whether a freshly started child sees a new grant without relaunching the app;
  - whether SMAppService accepts a self-signed, non-notarized app on macOS 27.
- Windows tray quirks (Windows 11 overflow pinning, re-adding the icon after an Explorer restart, the firewall prompt for a windowless child) are unverified until unit A3 runs on the PC.
