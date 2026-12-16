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
- **Time of the scrolling** (version 2, 2026-12-16): with the totals goes the time of the last scroll event on the sender's clock, in milliseconds. On macOS it is the event's own timestamp. The receiver needs it to play the scrolling out evenly (decision 3); 0 means unknown.
- **Time of the movement** (version 3, 2026-12-16): the same for the last movement. It was added for the first attempt at even dragging (decision 2) and nothing uses it now.
- **Order:** each discrete event carries the totals at its moment, so a click lands where the pointer was.
- **Resending:** unacknowledged events go out again after 20 ms, then with growing pauses up to 100 ms, and with every frame sent meanwhile. When movement stops, the last totals are repeated until the receiver confirms them.
- **One frame per wake-up:** events captured together are sent together.
- **Compatibility:** both sides announce support next to every ping and pong. Without it the old single events are used, so a pair keeps working while one machine is updated. Frames are never sent to a peer that did not announce support: old receivers drop the connection on longer datagrams. The announcement carries the highest version that is understood. Every version ignores higher numbers and rejects frames with a time it does not know, so the scroll time is only sent to peers that announced version 2 and the movement time to those that announced version 3, decided once per visit. With an older peer on either side everything works as before, without that time.
- **Leaving:** the receiver repeats its leave message until the sender confirms it. If a connection with an open epoch is lost or stops confirming, it is closed and both sides release everything at once.
- **One mode per visit:** streamed and single events are never mixed within a visit.

## Decision 2: one point is one pixel

Windows multiplies injected relative movement by the PC's pointer speed. The Mac's movement is already accelerated, so Perry divides by that factor and carries fractions. `pointer_speed` under `[incoming]` scales it per sender. With "Enhance pointer precision" on, Windows accelerates a second time; Perry logs a hint once.

### Even dragging

A dragged window moves less smoothly than the bare pointer. Measured on the Mac itself, without Perry: macOS reports movement every 8 ms, but with a button held only every 16.7 ms, which is the refresh of its screen, at every place where events can be tapped. So nothing more can be captured there, and about one frame in eleven on the PC's 59.94 Hz screen shows no movement.

**In use** (2026-12-16, `input-emulation/src/drag.rs`, Windows only): "Smoother dragging", `smooth_drag` under `[incoming]`, **off** by default so that the user can compare. It applies at once, also during a visit, and travels with "Sync settings".

- Each movement that arrives while the sender holds a mouse button is split: half is moved at once, the other half 8 ms later. Nothing waits for anything else, the sender's clock is not used, and nothing is caught up over a longer time.
- **Order:** the second half is moved at once before the next movement, a button, a key (also its release, as Shift can hold a drag straight), scrolling, the end of a visit and movement of another sender. So the press and the drop land exactly where the sender's pointer was, a click waits for nothing, and there and back are never added up, which matters at the edge of the screen.
- **Fast movement**, sooner than 12 ms after the last one, is not split: it needs no filling in. That is also what arrives bunched after a gap.
- **Refused steps, and input that goes through the helper** (an elevated window, a UAC prompt): the rest of that drag is moved as it arrives, one attempt per event.
- **Whole units:** the pointer speed and its fractions are applied to each half.
- A change of the setting releases what is held, like every change of these settings.

Simulated, 40 runs of 10 s with movement every 16.7 ms (not yet tried on the PC). The quiet link is up to 4 ms late with about one gap of 20 to 60 ms a second; the measured link is the one of decision 3, with its gaps and losses:

| | Quiet link, off | on | Measured link, off | on |
|---|---|---|---|---|
| Frames without movement | 7.2% | 3.1% | 14.8% | 9.2% |
| Extra delay on average, at most | 0 | 3.8 ms, 8 ms | 0 | 3.4 ms, 8 ms |
| Distance | exact | exact | exact | exact |

What is left are the gaps of the link, which this does not try to hide. `cargo test -p input-emulation frames -- --nocapture` prints the numbers.

**Tried first and removed:** the same day, drags went through the playout of decision 3, 28 ms behind the sender. It hid the gaps too, but the user found it "choppier/laggier than before" and "not as responsive as it is on mac". Learned: a delay that the hand steers against is noticed more than uneven steps; and with a button held there is only half as much movement to work with as without (the simulation had assumed every 8 ms).

With "Detailed logs", both machines log how regularly movement comes, at the end of a visit and at most every 10 s: `movement captured` (sender), `movement arrived` and, on Windows with "Smoother dragging", `movement of drags injected`. Only the number of events and the gaps between them are logged, with and without a button; pauses from 250 ms on are not gaps.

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
- The touch ends 150 ms after the last step. A contact without frames would expire after 400 to 500 ms. No phase information from the sender is needed.
- Contacts must never leave the device area, or the page jumps. The device is 10 m wide and the touch starts again in the middle near the edge.
- Error 87 means that the touch was lost; a new one is started.

### Even playout

Added on 2026-12-16. The Mac captures a scroll event every 8 to 17 ms (95%: 20 ms), but after short gaps of the Wi-Fi they arrive bunched (5%: 1 ms, median 17 ms, 95%: 34 ms, 99%: 67 ms between two). Scrolled as they arrived, the page stood still and then jumped. Now the touchpad path follows the sender's clock a little later:

- **Delay:** 36 ms behind the sender, counted from the fastest way the events took lately. What was held up on the way waits less, so the average is below 30 ms. Between two events the distance is interpolated, in a step every 8 ms.
- **Gaps:** with less than 14 ms left to play, the pace drops gradually, which hides gaps of up to about 40 ms. After a longer one the backlog is spread over 50 ms.
- **First step:** starts at once and is spread over the time until the delay is reached. A single step is done after about 50 ms.
- **Without times** (older sender): what is left is spread over 36 ms with each event.
- **Order:** a click, a key press (so also a modifier, after which the wheel is used), the end of a visit and another sender's scrolling first scroll the rest at once. Pointer movement does not wait. Turning around needs nothing, because the path is followed in order.
- **Failures:** the injection tells how many frames of a step Windows took, and only what is missing is sent again. If the touch is lost, the device is destroyed (so no old contact stays down) and a new touch goes on with that. A lift that failed destroys the device as well. If the touchpad cannot be used any more, what is missing goes by the wheel. Nothing is ever dropped or scrolled twice.
- **Timer:** tokio's timer follows the system tick on Windows, 15.6 ms, and nothing in Perry raises it. The standard library's `sleep` uses a high-resolution waitable timer, so a thread that only sleeps wakes the task for each step. The injection stays on the thread it was measured on. Without scrolling the thread waits and uses no CPU.
- The timestamps in the frames are still computed from the distance as above, not from the 8 ms.

Simulated with gaps and loss like the measured ones, steady scrolling, 20 runs of 10 s (not yet tried on the PC):

| | As they arrive | Played out | Played out without times |
|---|---|---|---|
| Most in 8 ms, compared to the average | 12.8 x | 2.2 x | 2.7 x |
| Longest stand-still (longest gap: 97 ms) | 97 ms | 54 ms | 63 ms |
| Standard deviation per 8 ms | 129% | 22% | 27% |
| Extra delay on average | 0 | 29 ms | 26 ms |
| Last step after the last event, at most | 0 | 56 ms | 39 ms |
| Distance | exact | exact | exact |

### When the wheel is used

Wheel events stay for older Windows, for mouse wheels, while a modifier is held (zoom and horizontal scrolling by key; Perry's own key presses count, and so do Ctrl, Shift, Alt and Windows on the PC's own keyboard), for windows that refuse input from normal programs, if the user has turned touchpad scrolling off, and with `touchpad_scroll = false` under `[incoming]`.

Whether the window in front refuses input is probed (a movement by nothing) when a touch starts, and the answer is kept while the same window is in front, for one second at most, so that scrolling in such a window does not pay the helper's round trip for every event. During a touch only a change of the window in front is looked at; then the touch ends at once and the rest goes by the wheel. Old-style programs get wheel messages from Windows and scroll about 1.8 times as far.

## Later

- The same virtual touchpad can carry pinch and three- or four-finger swipes (Phase 2).
- Clipboard text can use a second numbered stream over the same connection, which needs no extra port or firewall rule (Phase 3).
