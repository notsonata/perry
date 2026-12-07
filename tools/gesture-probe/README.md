# macOS gesture probe

This terminal tool collects evidence for Spike S1 (trackpad gesture delivery and suppression) and the Mac side of Spike S2 (scroll delta signs). It runs a Core Graphics event tap and a raw MultitouchSupport contact-frame listener.

## Build and run

From the repository root on the Mac under test:

```sh
cd tools/gesture-probe
cargo build
mkdir -p traces
./target/debug/gesture-probe --quiet-moves --duration 20 --jsonl traces/baseline.jsonl
```

Both sources run by default. The event tap defaults to listen-only with `--location session --placement head --mask all`. Use `--tap-only` or `--mt-only` to isolate a source. Pass a new path to `--jsonl` for each run. `--quiet-moves` suppresses individual move and drag records, with their counts still included in the tap totals. `--quiet` stops the per-event and per-frame terminal lines (the startup report, sequence summaries, warnings and totals still print, and `--jsonl` still records everything); use it for long runs so a slow terminal never holds up the trace. Ctrl+C stops the run and flushes the trace; a second Ctrl+C exits immediately.

`--consume` adds a second, **active** tap that subscribes only to the event family it drops (gesture types and/or `ScrollWheel`), so keyboard, clicks, moves and drags never pass through it. The listen-only tap still logs whatever `--mask` selects and is placed upstream of the active one; the startup report states the order. `--mask` only controls what is logged, not what is consumed. The active tap drops nothing until both taps are installed, and it stops dropping if the listen-only tap is disabled or a re-enable fails, so nothing is ever dropped without telemetry. Consume runs default to a 30-second limit. If either tap fails to install in a consume run, neither stays installed, the probe prints `THE CONSUME TEST IS NOT RUNNING`, and the exit status is 1.

### Known limitations (dev tool)

- **Private multitouch layout.** The 96-byte contact stride cannot be checked before a frame is read. If a macOS build changed the layout, decoding can read past the framework's buffer (worst case the probe crashes) before the frame is flagged `SUSPECT`. That is accepted for a spike tool; the startup line names the assumption.
- **Active-tap handoff.** The active callback hands its drop record to the logger with a non-blocking `try_send`. Rust's channel can still briefly take a lock to wake the writer. This can only delay an event that is about to be dropped anyway; keyboard and mouse input never passes through the active tap.
- **Shutdown with a stalled stdout.** If stdout is a pipe nobody reads, shutdown can take until the watchdog (about 8 s) and exit 1. The JSONL trace is complete with its totals in that case. In a normal terminal this does not happen; use `--quiet` for long runs. MultitouchSupport may print its own diagnostics directly to stdout.

Check the startup permission report and confirm the requested sources started. In **System Settings → Privacy & Security**, grant **Input Monitoring** to the terminal app that launches the probe. Grant the same terminal **Accessibility** for active runs, then quit and reopen it. A HID tap can be rejected for an unprivileged process. If that happens, record the failure and its diagnostic. [Apple’s event-tap documentation](https://developer.apple.com/documentation/coregraphics/cgevent/tapcreate%28tap%3Aplace%3Aoptions%3Aeventsofinterest%3Acallback%3Auserinfo%3A%29?language=objc)

## Spike S1

1. Record the macOS build, trackpad, and Trackpad settings for page swipes, Spaces, Mission Control, App Exposé, and zoom. Use the same settings across runs. Choose a local app that responds to horizontal page swipes and pinch, and give it history and zoomable content. Open multiple Spaces for the desktop tests. Try each gesture on its own, lift all fingers, and pause before repeating it.
2. Quit Lan Mouse and run the baseline below. Record the tap event types and scroll phases, plus the multitouch sequence’s max fingers, centroid delta, and spread change. Record any local action you see, such as page navigation, zoom, Spaces switching, or Mission Control.
3. Start Lan Mouse and repeat with its Mac cursor captured and sending to the Windows PC. Start the probe before crossing onto the remote screen, and identify the captured part of the trace. Run the HID tap and the session-tail tap separately. HID is upstream of Lan Mouse’s session tap. Session tail shows what reaches the probe after Lan Mouse’s session-head tap processes events. If the HID tap fails to install, mark that run unavailable.
4. Quit Lan Mouse again. Repeat each gesture once with `--consume gestures` and once with `--consume scroll`. If the local action still occurs in both single-family runs, repeat that gesture with `--consume gestures+scroll`, so you know whether dropping both families together suppresses it. Verify that the active tap installed and check what it actually dropped: `tap_drop` records and the dropped counts in the exit totals. (`DROPPED` on a listen-only line is only the filter's prediction.) Record whether the local action still occurs. Distinguish a run with zero matching events from one that actually dropped events. The consume check is unavailable if the tap fails to install or is disabled during the gesture.

```sh
./target/debug/gesture-probe --quiet-moves --duration 30 --jsonl traces/s1-baseline.jsonl
./target/debug/gesture-probe --quiet-moves --duration 30 --location hid --jsonl traces/s1-capture-hid.jsonl
./target/debug/gesture-probe --quiet-moves --duration 30 --location session --placement tail --jsonl traces/s1-capture-tail.jsonl
./target/debug/gesture-probe --quiet-moves --consume gestures --jsonl traces/s1-consume-gestures.jsonl
./target/debug/gesture-probe --quiet-moves --consume scroll --jsonl traces/s1-consume-scroll.jsonl
./target/debug/gesture-probe --quiet-moves --consume gestures+scroll --jsonl traces/s1-consume-both.jsonl
```

Use the default `--mask all` for these runs. `--mask lan-mouse` reproduces Lan Mouse’s tap registration for comparison and excludes gesture-family event types. If you need more time, repeat the command with a fresh trace path per gesture.

Fill each cell with **tap events and phases / multitouch summary / local action**. For consume runs include the types and counts actually dropped.

| Gesture | Baseline | Capturing, HID | Capturing, session tail | Consume gestures | Consume scroll | Consume both (if needed) |
| --- | --- | --- | --- | --- | --- | --- |
| Two fingers left | | | | | | |
| Two fingers right | | | | | | |
| Three fingers up | | | | | | |
| Three fingers down | | | | | | |
| Three fingers left | | | | | | |
| Three fingers right | | | | | | |
| Four fingers up | | | | | | |
| Four fingers down | | | | | | |
| Four fingers left | | | | | | |
| Four fingers right | | | | | | |
| Pinch in | | | | | | |
| Pinch out | | | | | | |

## Spike S2

1. Quit Lan Mouse. Turn on **Natural scrolling** in **System Settings → Trackpad → Scroll & Zoom**. Open a view with room to scroll vertically and horizontally.
2. Run the command below. Scroll down, pause, then scroll right. Note the direction the content scrolls and the physical direction your fingers move.
3. For both directions, record the sign of the nonzero point delta on the primary axis (`point_v` for down, `point_h` for right) and the raw field 137 (`f137` in stdout, `inverted_137` in JSONL). Use the events during finger movement with `continuous` set and momentum phase zero.

```sh
./target/debug/gesture-probe --tap-only --quiet-moves --duration 20 --jsonl traces/s2-natural.jsonl
```

| Scroll direction | Physical finger direction | Point delta sign | Field 137 |
| --- | --- | --- | --- |
| Down | | | |
| Right | | | |

The probe's value is the **raw** delta, before Lan Mouse's capture converts the sign (`input-capture/src/macos.rs`, using field 137). It is not the value that gets sent. The forwarded and received values come from Lan Mouse's own trace logging, so the cross-machine trials run both daemons with `LAN_MOUSE_LOG_LEVEL=trace`. The sender then logs each forwarded event as `(<handle>): Input(Pointer(Axis { time: .., axis: .., value: .. }))` for trackpad scrolling or `... AxisDiscrete120 { axis: .., value: .. } ...` for a mouse wheel (`src/capture.rs`), and the receiver logs each applied event as `scroll(<axis>, <value>) <-<-<-<-<- <address>` or `scroll-120 (...)` (`src/emulation.rs`). Axis 0 is vertical and axis 1 is horizontal.

4. **Mac → Windows.** Start both daemons with trace logging and natural scrolling still on, and move the Mac cursor onto the PC. In a scrollable Windows window (a long web page that also scrolls sideways), move two fingers on the trackpad the same way as step 2. Record the sign of the forwarded value in the Mac log, the sign of the received value in the Windows log, and which way the Windows content moved. Optionally run the probe at the same time (`--tap-only --location hid --quiet-moves --jsonl traces/s2-mac-to-win.jsonl`) to tie the raw delta to the forwarded one.
5. **Windows → Mac.** Move the PC cursor onto the Mac. Scroll the PC mouse wheel down and, if the PC has a tilt wheel or touchpad, sideways, over a scrollable Mac window. Record the forwarded sign in the Windows log, the received sign in the Mac log, and which way the Mac content moved.

| Trial | Axis | Input | Sent value sign | Received value sign | Destination content moved | Same as the input's local behavior on the sending machine? |
| --- | --- | --- | --- | --- | --- | --- |
| Mac → Windows | Vertical | Two fingers up | | | | |
| Mac → Windows | Horizontal | Two fingers left | | | | |
| Windows → Mac | Vertical | Wheel down | | | | |
| Windows → Mac | Horizontal | Tilt or swipe left | | | | |

A "no" in the last column means that axis needs `invert_vertical` or `invert_horizontal` on the receiving machine by default. A sent and received sign that differ point to the protocol or emulation layer rather than the capture side.

## Reading the logs

- Use `ms` to align callback arrivals on the probe’s monotonic clock. The CGEvent timestamp and MultitouchSupport frame timestamp are also logged separately and use their respective API’s units.
- `tap` records carry the raw type, flags, and either scroll fields or the nonzero integer and double fields for gesture and other event types outside the Lan Mouse mask. Gesture names use the AppKit enum values as labels. Raw values are the evidence when interpreting those undocumented Quartz event types and fields. Known keyboard event types include metadata without keycodes or text.
- `tap_drop` records come from the active tap in consume runs and are the ground truth for what was dropped. The exit totals also report `log records not queued: N`; anything above 0 means the trace is incomplete (the queue was full), so repeat that run with `--quiet`.
- `mt` records show raw contact count and how many contacts are in states 3 or 4 (making contact or touching). A sequence starts at the first down contact and ends at the first valid frame with no contact down (hovering or lifting contacts do not keep it open). Its centroid displacement and spread change compare the first and last frames at peak down count. A spread decrease indicates the contacts moved closer together.
- MultitouchSupport is a private framework. The probe assumes the 96-byte contact layout from OpenMultitouchSupport's `OpenMTInternal.h` and prints that assumption at startup. Frames with more than 20 contacts are skipped unread. Frames that fail the sanity checks (out-of-range positions, states or values, implausible contact counts, frame-number mismatches) are logged as `SUSPECT` with the reason and left out of the sequence summaries. If every frame of a real multi-finger run is suspect, the layout is wrong for this macOS build; record the reasons instead of using the data.
