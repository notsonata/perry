# ADR 0002: Windows input helper for UAC prompts

- **Status:** Accepted (2026-12-15). Installed on the PC the same day: input from the Mac works on UAC prompts, and Windows reported the refusals that the default routing relies on. The rest of the checklist below is open.
- **Context:** When a UAC prompt is on the PC's screen, input from the Mac stops. The prompt lives on the secure (Winlogon) desktop, where Windows refuses `SendInput` from a normal process. The same refusal happens while an elevated window has focus.
- **Source:** advisor consult (Claude Fable 5.2), checked against the code at `a1290df`. Windows behaviour marked "check" was not verified there.

## Decision

1. **A small separate helper.** `perry-input-helper.exe` runs as a LocalSystem service. The service keeps one agent process in the active console session, started with its own duplicated token. Only that kind of process can open the secure desktop. The daemon and the tray stay unprivileged.
2. **It only injects input.** Fixed 17-byte frames with mouse (`dx`, `dy`, `data`, `flags`) or key (`scan`, `flags`) fields, checked against a flag whitelist, and a one-byte answer. No commands, paths or strings.
3. **Direct first.** The daemon calls `SendInput` as before and asks the helper only when that returns 0. Without the helper nothing changes. `PERRY_INPUT_HELPER=fallback|always|off` selects the order, because Windows does not document that a blocked `SendInput` returns 0.
4. **Pipe access:** SYSTEM and the logged-on user of that session, local clients only, one client, same session. The daemon checks that the pipe belongs to SYSTEM before it sends anything.
5. **Not on the lock or login screen.** The agent refuses while the session is locked, not the active one, or while it cannot tell.
6. **Bounded.** One overlapped round trip with a 50 ms limit; after a failure the helper is left alone for 1 s.
7. **The daemon alone tracks held keys.** It already sends a refused release again, through either path. A second list in the agent could disagree with it.
8. **Installed once,** from Perry's menu ("Allow input on UAC prompts", after a confirmation that names the risk) or an elevated terminal: `perry-input-helper install` copies it to `%ProgramFiles%\Perry` and registers the service, then waits until the agent answers; if it does not, the previous state is restored. `uninstall` removes all of it.

## Rejected

- **The whole daemon as SYSTEM** (upstream #373): puts the network code, the user-writable config with its hook commands and the open local IPC port into a SYSTEM process.
- **`uiAccess`, or running elevated** (upstream #565): reaches elevated windows but not the secure desktop.
- **Turning off the secure desktop:** weakens UAC for the whole machine and still needs `uiAccess`.
- **Checking the client's path:** pointless while the daemon runs from a user-writable folder and the local IPC port is open. Revisit with the Windows packaging (A3).

## Consequences

- **Security:** whoever can make Perry produce input on the PC can now also answer UAC prompts and use admin windows. On an administrator account that means administrator rights. This includes:
  - the paired Mac, and anyone who controls it;
  - any program running under the same Windows account;
  - other local users of the PC: the daemon's local port `127.0.0.1:5252` has no access check (upstream design), so they can approve a key of their own. That hole exists without the helper, for normal windows only.

  Nobody can type a password they do not know this way. It matters most with UAC set to "Always notify", and on a PC shared with people you do not trust.
- The helper reaches every screen on the secure desktop of an unlocked session, also the one after Ctrl+Alt+Del.
- A local user can occupy the pipe's name or its only connection and so switch the helper off. Perry then behaves as without it.
- A few events may reach the lock screen in the instant the PC locks, and pointer motion for up to 200 ms.
- **Returning to the Mac:** edge detection is a hook on the normal desktop. While a prompt is up the pointer cannot cross back; answer the prompt or use the release shortcut. Crossing over an elevated window may fail too (check).
- Remote Desktop sessions get no agent and behave as before.

## PC checklist

1. Before installing: with an admin window focused, and with a prompt up, does the daemon log "SendInput refused"? If input is lost without that line, change the default to `always`.
2. Install. The service runs, and `status` reports the agent and a pipe owned by SYSTEM.
3. From the Mac, on a prompt: move, click Yes, type, Esc.
4. After it closes: input is normal, the pointer returns to the Mac and nothing is stuck. Repeat with Shift pressed before the prompt and released during it, with a key held while the prompt closes, and with a key held while the PC locks.
5. Admin terminal and Task Manager: type, click, drag.
6. Cross the edge with a prompt up and with an elevated window at the edge; write down what happens.
7. Lock the PC: Mac input does nothing. Unlock: it works again. Type and click on the Mac while pressing Win+L, and after waking from sleep: nothing may reach the lock screen.
8. End the agent (it comes back) and stop the service while in use (no freeze, behaviour as without the helper).
9. Sign out and in, reboot, sleep and wake.
10. From a low-integrity program, opening the pipe is denied.
11. Install again while it runs, then uninstall: no service, files or folder left.
