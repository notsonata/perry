# ADR 0003: Reliable input stream, 1:1 pointer, touchpad scrolling

- **Status:** Accepted (2026-12-15). Built and reviewed; not yet used on the real machines.
- **Context:** The user reported dropped letters, bad pointer feel and sluggish scrolling (Mac controls PC). Measured on 2026-12-15 by recording the same events on both machines.

## What was measured

| | Result |
|---|---|
| Events from the Mac's event tap that reached Windows | pointer 98.1%, scrolling 98.9%, keys 96–98% |
| Perry's own path over loopback | 12,000 of 12,000 |
| Plain UDP, Mac to PC, one packet every 8 ms | 2 of 5,000 lost |
| Same, three packets back to back every 8 ms | 42 of 7,500 lost, often all three |
| Same, one packet every 8 ms, marked as voice | 19 of 2,500 lost, mostly multiples of 512 ms apart |
| Windows pointer speed on the PC | 7 of 20, "Enhance pointer precision" off: 100 units move 62.5 pixels |

- Every event is one unacknowledged datagram. A lost key press is a lost letter. A lost release leaves the key held, so its next press is dropped as a repeat.
- The regular gaps fit the Mac's Wi-Fi radio leaving the channel for AirDrop and Handoff (AWDL). Perry cannot prevent that and has to live with loss.
- The 50 ms event suppression after warping the cursor is not the cause: pointer events kept their 8 ms rhythm during capture.

## Decision 1: an input stream that survives loss

A pure state machine (new crate, no I/O, no OS code) sits between capture and the DTLS connection, and between the connection and emulation. UDP stays, because TCP would stall all input behind every lost packet.

- **Epoch:** every time control enters a machine, a new numbered epoch starts. Frames of older or closed epochs are ignored.
- **Discrete events** (enter, key, modifiers, button, scroll phase, leave) are numbered. Every frame carries all of them that are not acknowledged yet, oldest first. The receiver applies each exactly once and in order, and acknowledges the next number it expects.
- **Movement and scrolling** are sent as running totals since the start of the epoch. The receiver applies the difference to what it has applied already, so a lost frame is made up by the next one.
- **Order:** each discrete event carries the totals at its moment, so a click lands where the pointer was.
- **Resending:** unacknowledged events go out again after 20 ms, then with growing pauses up to 100 ms, and with every frame sent meanwhile. When movement stops, the last totals are repeated until the receiver confirms them.
- **One frame per wake-up:** events captured together are sent together.
- **Compatibility:** both sides announce support next to every ping and pong. Without it the old single events are used, so a pair keeps working while one machine is updated. Frames are never sent to a peer that did not announce support: old receivers drop the connection on longer datagrams.
- **Leaving:** the receiver repeats its leave message until the sender confirms it. If a connection with an open epoch is lost or stops confirming, it is closed and both sides release everything at once.
- **One mode per visit:** streamed and single events are never mixed within a visit.

## Decision 2: one point is one pixel

Windows multiplies injected relative movement by the PC's pointer speed. The Mac's movement is already accelerated, so Perry divides by that factor and carries fractions. `pointer_speed` under `[incoming]` scales it per sender. With "Enhance pointer precision" on, Windows accelerates a second time; Perry logs a hint once.

## Decision 3: scroll as a touchpad

Windows 11 24H2 and later can create a synthetic precision touchpad (`CreateSyntheticPointerDevice2`, gesture-only). Two virtual fingers follow the scroll distance from the sender. Tried on the PC (build 26300) on 2026-12-15, in Edge and Chrome, without elevation and without a real touchpad:

| Same input, 1556 pixels wanted | Touchpad | Small wheel events |
|---|---|---|
| Scrolled | 1558 | 1547–1556 |
| Page behind the input | 2–16 ms | 98–102 ms |
| First movement after | 34–44 ms | 54–65 ms |

What the implementation relies on, all measured there:

- Windows takes the scroll speed from the timestamps in the frames, not from real time: pixels per mm = 3.78 x (1 + v / 50), with v in mm/s, constant at 18.9 from 200 mm/s. Perry pretends a steady 40 mm/s, which gives 6.80 pixels per mm, so **one point on the sender is one pixel**. For fast steps the time per frame is capped at 100 ms and the distance follows from the formula.
- The first 2.7 mm of a touch are swallowed. Perry sends them as one jump, so scrolling starts at once.
- The sender's own momentum is used instead of Windows' inertia: a motionless frame with a late timestamp before lifting leaves none.
- The touch ends after 150 ms without scrolling. A contact without frames would expire after 400 to 500 ms. No phase information from the sender is needed.
- Contacts must never leave the device area, or the page jumps. The device is 10 m wide and the touch starts again in the middle near the edge.
- Error 87 means that the touch was lost; a new one is started.

Wheel events stay for older Windows, for mouse wheels, while a modifier is held (zoom and horizontal scrolling by key), for windows that refuse input from normal programs, if the user has turned touchpad scrolling off, and with `touchpad_scroll = false` under `[incoming]`. Old-style programs get wheel messages from Windows and scroll about 1.8 times as far.

## Later

- The same virtual touchpad can carry pinch and three- or four-finger swipes (Phase 2).
- Clipboard text can use a second numbered stream over the same connection, which needs no extra port or firewall rule (Phase 3).
