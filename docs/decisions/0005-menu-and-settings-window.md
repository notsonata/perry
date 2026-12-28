# ADR 0005: Menu and settings window

- **Status:** Accepted (2026-12-15).
- **Context:** The user asked for a menu bar / taskbar UI that is the same on macOS and Windows, with start, stop, restart, settings and logs. [ADR 0001](0001-app-shell.md) planned "a simple dropdown, and a bigger UI if needed" and reserved a separate `eframe` process for the latter.

## Decision

1. **The dropdown is for daily use** and is built from the same model on both systems:
   - one status line ("Perry is running", "… is stopped", what is wrong) and one for the connection;
   - only when needed: the last problem, missing permissions, new devices waiting for approval;
   - one on/off item per device, and "Share clipboard text";
   - Start or Stop, Restart;
   - "Settings…", "Logs…", "Quit Perry".

   Everything set once (positions, fingerprint, launch at login, UAC prompts, the config file) moves to the window.
2. **The window is the same binary in its own process** (`perry --window`), started by the app and built with `eframe`. A crash or a driver problem there cannot take down the menu or the input, its memory is only used while it is open, and the two event loops stay apart.
3. **Pages:** Devices, Mouse & keyboard, General, Logs. The service's status with Start, Stop and Restart is visible on all of them.
4. **Two connections.** Devices and input settings go over `lan-mouse-ipc` directly to the service, like the app's own requests. What only the app knows or may do (the service process, permissions, launch at login, the UAC helper, log files) goes over the window's stdin and stdout, one JSON value per line (`perry-tray/src/control.rs`). No new port or socket.
5. **The service owns the input settings.** `SetIncoming` changes `[incoming.default]`, applies it at once and saves it. A device with a section of its own in the config file keeps it; the window only edits the default.
6. **Stopped means stopped.** If the user stops the service, it stays stopped, also after Perry is started again. A service that Perry did not start can be used but not stopped or restarted.
7. **Logs:** the service and the app write to one file each, which are rotated. "Detailed logs" raises the service's level to `debug`. Keys and clipboard content are not logged at any level Perry sets.
8. **Sync settings** (added 2026-12-16). "Sync settings…" on the page Mouse & keyboard replaces `[incoming.default]` on the devices the user checks by the one of this computer, after showing what it contains. Nothing else is synced, and sections for single devices stay as they are there.
   - It travels over the connection that carries the input, in either direction, as one small datagram that is repeated until it is confirmed (`src/settings_sync/`). Devices announce support along with the pings; one that does not is never sent any settings, because older versions end the connection on long datagrams. The window then asks to update Perry there.
   - The receiver applies a request once, and confirms it after the settings are saved. It refuses devices that are not allowed at that moment, values that are out of range, and a request that is older than one it accepted from the same run of the sender. It does not ask its user: an allowed device can control the computer anyway.
   - The window's request carries the settings it showed and, for each device, the host name, port and fixed addresses it stood for. A handle that belongs to another device by then gets nothing. A connection is the device's if this side opened it for it, or if the peer opened it from an address that no other device has; "too old" is only said of a connection that is known to be alive.
   - A device that is switched off in Perry cannot be chosen. Connecting to it would also start to share the clipboard with it.
   The last sync (with whom, when, what failed) is shown above the service's state on both sides, also if the window is opened later (`FrontendEvent::LastSync`, kept until the service ends, shown for 12 hours). The dialog closes when all has worked.

9. **Each setting has one place** (2026-12-29, replaces the lists in 1 and 3). The user found the menu too full, and settings that repeated it hard to follow.
   - The menu has only what is used every day: the status, one choice for the sound of all devices, "Settings…", Stop and Quit. A microphone or camera that is on is shown with a way to stop it (ADR 0007). Switches per device appear only if there is something to choose, Restart and the logs only if something is wrong. The clipboard, and who may use a microphone or camera, are in the window only.
   - Pages: Devices, Audio & camera, Mouse & keyboard, General. Logs belong to General. Stop is on all of them, Restart in General and wherever something is wrong.
   - Devices is a grid like the desk. A device is chosen for a cell or dragged to it, and two devices change places. At first it had only the four places around this computer, which the user rejected on the same day because it does not work for three or more devices: now it has no end ([ADR 0014](0014-arrangement.md)). Below is all about the one that is selected, once. A device that is not used has no place.
   - A computer shows only what it can use or decide. Permissions appear while one is missing, the camera once another device can use it, and the virtual camera once a camera is offered.
10. **The menu stays native, with symbols and a limited width** (2026-12-29). A long device name made it too wide. Asked for: two lines, moving sideways if that is not enough, and symbols.
   - The items are still those of the system, so keys, highlighting and check marks are too. A menu drawn by Perry itself could do more on Windows (two lines in every entry, moving smoothly), but would have to imitate all of that.
   - macOS 27 hides the images of menu items unless an item asks for them (`preferredImageVisibility`), and does not draw an image in a title after a line break, or in a disabled item. So a moving text is one image with both lines, and the status is an entry that can be clicked: it opens the fitting page.
   - Items of Windows have one line. A long one is split into two with the same action; one with a check mark or a submenu cannot be, and moves by whole characters.

## Consequences

- `perry` grows by the GUI toolkit, also for those who never open the window. The menu's process does not initialise it.
- Changing settings in the window rewrites `config.toml` without its comments, as approving a device always did.
- The window needs the same build as the app that starts it, which being the same file ensures.
