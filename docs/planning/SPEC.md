# Perry: Spec

Two-way Mac ↔ Windows input sharing with gesture shortcuts.

Perry is a fork of [feschber/lan-mouse](https://github.com/feschber/lan-mouse) (GPL-3.0-or-later; the fork stays GPL-3.0-or-later).

Related: [TECHNICAL_DESIGN.md](TECHNICAL_DESIGN.md), [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md), [../tasks.md](../tasks.md).

## Brief

Share keyboard, mouse and trackpad between a MacBook (macOS) and a Windows PC in both directions:

- The PC's mouse and keyboard can control the Mac.
- The Mac's trackpad and keyboard can control the PC.
- Whichever device is touched takes over (Lan Mouse already works this way).

Additions on top of Lan Mouse:

1. Per-peer modifier remapping (e.g. Mac Cmd → Windows Ctrl).
2. Per-peer scroll inversion (vertical and horizontal independently).
3. Mac trackpad gestures turned into configurable shortcuts on Windows (back/forward, Task View, desktop switching, zoom).
4. Clipboard sync (text first).

## Scope

### MVP (Phases 0–3)

- Bidirectional control between one Mac and one Windows PC on a LAN.
- Receiver-side, per-peer config for modifier remapping and scroll inversion.
- Gesture recognition on the Mac while it is sending input to the PC. Semantic gesture events go over the existing protocol, and Windows runs the configured shortcuts.
- Text clipboard sync in both directions.
- Runs as an app on both machines (decided 2026-12-07): a macOS menu bar app and a Windows notification-area ("taskbar") app. A simple dropdown covers daily use (status, peers, pairing, open config, launch at login, quit). A bigger window only where a dropdown is not enough. Nothing is started from a terminal, so macOS permissions attach to the app.

### Non-goals (explicitly out of the MVP)

- Native or continuous Windows gestures (virtual Precision Touchpad driver, USB HID board). Gestures are discrete shortcuts only; pinch is approximated with Ctrl+wheel steps.
- Gestures from a PC touchpad into the Mac.
- Audio, microphone, camera and files. They were asked for on 2026-12-16 and follow after the MVP: Phase 5.
- A fancy GUI. A short menu and a plain settings window (since 2026-12-16, ADR 0005). Upstream's GTK frontend is left as is and is not required for Perry's builds.
- More than two machines. Asked for on 2026-12-29: [ADR 0014](../decisions/0014-arrangement.md).
- Linux-specific work beyond keeping the upstream build green.
- Multi-monitor edge cases beyond what upstream already supports.
