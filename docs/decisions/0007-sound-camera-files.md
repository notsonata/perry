# ADR 0007: Sound, camera and files

- **Status:** Accepted (2026-12-16). Files: [ADR 0008](0008-dragging-files.md). Sound: [ADR 0010](0010-sound.md), which changes decision 5 for sound: one switch for each machine.
- **Context:** The user asked for "the other peripherals as well like the plan. microphone, camera, speakers, and dragging and dropping files between machines". The plan had sound as an optional last phase and files as a non-goal.
- **Sources:** three research reports, a test of the virtual microphone on the PC, and an advisor consult (Claude Fable 5.2), all 2026-12-16.

## What is possible on these machines

The drivers in this table are those of 2026-12-16. [ADR 0015](0015-every-direction.md) (2026-12-29) has the ones since then, and all directions.

| | Mac → PC | PC → Mac |
|---|---|---|
| Speakers | Core Audio process tap, permission "System Audio Recording" | WASAPI loopback, no driver |
| Microphone | the virtual microphone that Steam installs, or VB-CABLE | BlackHole |
| Camera | `MFCreateVirtualCamera` with our own media source, one administrator prompt | not without a paid Apple account (and the PC has no camera) |
| Files | yes | yes |

Steam's virtual microphone works cleanly only in WASAPI exclusive mode and in the microphone's own format (44.1 kHz, mono, 32-bit integer on the PC). Shared mode is garbage. It adds 10 to 23 ms. (Also only with parts of 16 ms or more, as found on 2026-12-26: [ADR 0011](0011-microphones.md).)

## Decision

1. **Never in the service.** The release profile aborts on a panic, and a busy disk or an audio library must not disturb input. The app starts helpers, `perry --files` and `perry --media`, like it starts the window, and talks to them over stdin and stdout.
2. **The app asks for the macOS permissions,** the helpers use them as its children.
3. **Own connections.** Media and files each use a QUIC connection (`quinn`, TLS 1.3) of their own, with the existing certificate and the list of allowed devices. The PC opens it to a second UDP port on the Mac, so its firewall needs no new rule; other pairs try both directions. The input connection only carries a small announcement with the ports. Separate sockets also allow separate priorities on the Wi-Fi: input and sound high, video lower, files in the background with a rate cap.
4. **No general channel mechanism.** QUIC has streams, datagrams and flow control. Shared are only dialling, authentication and the announcement.
5. **Consent.** The machine a microphone, camera, sound or file comes from or goes to decides, for each device, and everything is off until the user turns it on there. These switches are kept by the app. They are never taken over `lan-mouse-ipc` (any program on the PC can use that port) nor from another device's "Sync settings".
6. **Visible.** While a microphone or camera is in use, both machines show it. Capture stops on disconnect, lock, sleep and when the approval is taken back, and a microphone does not start again silently ([ADR 0011](0011-microphones.md): except after a short disconnect).
7. **No loops.** Each side leaves out what it plays itself for the other one when it captures sound. Headphones are recommended when a microphone and the speakers are shared at the same time. BlackHole must not be the Mac's output while it is used as a microphone.
8. **Files are dragged across the edge, without a "Send files" step** (the user, 2026-12-16: "drag and drop thru the windows. we can have a placeholder first and when the user drops we can initiate the upload"). Crossing sends only an offer: names, kinds and sizes. The other machine shows it under the pointer at once and drags it on as its own. Only a drop asks for the contents, and the files appear where they were dropped and fill up. Programs that insist on finished files get them by way of Downloads. Copies only. Names are cleaned, links are not followed, files are written under a temporary name, get the system's "from the internet" mark and are never opened.
9. **Camera:** hardware H.264 from the start. Single pictures (MJPEG) would lose about three of four at 2% loss.

## Order

| Step | Size |
|---|---|
| 0. Windows: the pointer stays while a button is held, so no drag is left stuck (done) | S |
| 1. Link and file transfer (offer, then pull after the drop) | M |
| 2. Dragging files across the edge: probes on both machines, then taking over and going on with the drag on each system | XL |
| 3. Speakers PC → Mac, with jitter buffer and drift correction | L |
| 4. Speakers Mac → PC | M |
| 5. Microphone PC → Mac | M |
| 6. Microphone Mac → PC | M |
| 7. Camera Mac → PC | XL |

## To find out on the way

- Before 2: the pointer's delay on the real Wi-Fi next to a full-speed transfer and next to a sound stream, with and without priorities.
- Before 3 and 4: whether the permission questions name Perry, and whether the grants survive an update; whether the PC's sound can still be captured while its output is muted; a muted tap on the Mac, and what a crash of the helper leaves behind.
- Before 5 and 6: whether Perry can tell that a program listens to the virtual microphone, so that the real one is only open while it is needed.
- Before 7: a still picture as a virtual camera from an unsigned file, in Zoom, Discord and a browser. If that fails, the camera is dropped.

## Found out: dragging files (2026-12-16, with `tools/drag-probe-*` on both machines)

| | macOS 27.2 | Windows 11, build 26300 |
|---|---|---|
| Noticing a drag of files from outside | change count and `public.file-url` on the drag pasteboard, readable without a question, 164 ms after the press | only hints (the mouse is captured by `CLIPBRDWNDCLASS`, a `SysDragImage` window exists); names at `DragEnter` |
| Own window at the edge → the drag is over it | 215 ms | 454 ms (bottom edge, over the taskbar) |
| needs an injected movement for that | yes; the probe waited 150 ms before it tried | yes; same, and then 300 ms of small movements |
| Injected release → dropped on the own window | 32 ms | 3 ms, and the source's drag has ended |
| Real button afterwards | counts as up; its later release does no harm | the same |
| Going on: injected press → drag runs | 42 to 80 ms, from a window that is not in front | `DoDragDrop` after 26 to 79 ms, runs with the first movement |
| Drop → contents asked for | 37 ms; the file exists at once | 88 ms; the first file exists after 92 ms, the next ones one after the other |
| The target stays usable while contents come slowly | Finder answers within 29 ms | Explorer within 3 ms, with `IDataObjectAsyncCapability` |
| Folder | not completed (another window came over the target) | works |
| Cancelling | Escape: ends after 570 ms, contents are not asked for | **injected Escape does not cancel**; `QueryContinueDrag` returning cancel ends it in 8 ms |

So: move the pointer a little as soon as the own window is shown, cancel on Windows through the source, and expect about a quarter to half a second at the edge unless that gets faster.

## Left out

The PC's camera on the Mac, audio drivers of our own, echo cancellation of our own, sound per program, resuming transfers, synchronising folders, moving instead of copying.
