# ADR 0008: Dragging files from one machine to the other

- **Status:** Accepted (2026-12-16). Being built.
- **Context:** [ADR 0007](0007-sound-camera-files.md), step 2. The user wants to drag files across the edge where the other device is, see a placeholder at once, and have them uploaded when they are dropped. What each system can do was tried with `tools/drag-probe-*`, see there.

## Decision

1. **One helper process, `perry --files`,** started by the app while "Drag files between devices" is on. It owns everything about files: its nearly invisible windows, the native drag, and the connection for the contents (`peer-link`, `file-transfer`). So no contents and no paths ever pass through the app, the service or their interfaces. If it crashes, input goes on. Its main thread runs the system's event loop, a tokio runtime runs the network.
2. **It talks to the service over `lan-mouse-ipc`** like the window does, and to the app over stdin and stdout (one JSON value per line) about switches, progress and errors. What goes over `lan-mouse-ipc` is harmless if another local program sends it: no names, no paths, only "there is a drag". At most, such a program can take the helper's place and so keep dragging off until Perry restarts.
3. **One switch for all allowed devices**, off until it is turned on, on both machines. Files only go where the user drags them, so there is none per device.

## How it goes

```text
source machine                                   target machine
service: button held, pointer at the edge
   DragAtEdge{drag, at} ->  helper
helper: own window under the pointer, small movement,
   the system says which files; releases the button
   (the system's button is up from now on)
helper: offer to the target over QUIC      ----> helper: shows nothing yet, keeps the offer
   TakeDrag{drag} ->        service
service: crosses; Enter, then Drag{drag} ------> service: keeps back buttons and keys
   real movement and release are sent on            DragArrived{drag} -> helper
                                                 helper: card under the pointer
                                                    DragReady{drag}   -> service
                                                 service: injects the press into the card
                                                 helper: native drag starts
                                                    DragRuns{drag}    -> service
                                                 service: passes on what it kept back
user lets go                               ----> service: injects the release
                                                 helper: dropped; pulls the contents, the files
                                                    appear and fill up
```

- **Not files** (text, a window, a selection): the helper answers `LeaveDrag`, or nothing within 600 ms. Nothing happens and the pointer stays, as today.
- **Limits:** without `DragReady` within 500 ms, or `DragRuns` within 500 ms after the press, the service gives the drag up: what it kept back is dropped, and a button it has pressed is released only after the helper has cancelled.
- **Cancelling:** Escape on either keyboard, the end of the visit, a lost connection, or the helper. The service sends `DragCancelled`, waits for `DragEnded` (at most 200 ms) and only then releases the button, so that nothing is dropped by accident. The one exception: if the emulation itself fails during a drag, it releases everything at once, and the files are dropped where the pointer is. On Windows the source cancels through `QueryContinueDrag`, as injected Escape does not.
- **On the source** `DragCancelled` answers a `TakeDrag` that cannot be followed: later than 12 s (the helper normally needs a few hundredths, but see [below](#files-that-are-not-on-the-disk-yet-2026-12-25)), or the user has let go meanwhile. It also comes if the pointer is back before the release. The helper then withdraws its offer; no `DragEnded` is needed.
- **The end of the helper's connection** to the service counts as `FilesReady(None)`.
- **The left button alone** starts a drag, held on either machine, see below.
- **Back over the edge** with the drag: not in the first version, the pointer stays on the target while the button is held.

## While one machine is controlled from the other

This is the usual case for PC to Mac: the Mac's trackpad controls the PC, the user picks up a file there and drags it back over the edge. The button is held on the **target**, and its release will never come from the source.

```text
source (PC, controlled)                          target (Mac, its trackpad is held)
service: the button a peer holds is down, the
   pointer is at the edge to that same peer
   DragAtEdge, take-over, TakeDrag: as above
service: crosses; Enter, then Drag{drag, yours} --> service: gives its capture up as always;
   the drag is over for it                          the real button is still held
                                                 DragArrived, DragReady, the injected press,
                                                    DragRuns: as above
                                                 the real movement drives the native drag
                                                 user lets go: the system drops by itself,
                                                    the service only releases what it pressed
```

- `yours` in the `Drag` record says that the receiver's own user holds the button.
- Only to the device that holds the button. With a third device nothing happens at the edge, as today.
- The user may let go before the native drag runs. If the release still went to the source, the source cancels. If it came after the crossing, but before the target had given its capture up, the target cancels and nothing is dropped. After that, the target's capture reports it; the service treats it like a peer's release that it kept back, and releases the button it has pressed once the drag runs.
- The target presses the button only after its capture has been given up and has said whether the own button is down: before, the press would be captured. Without that within the 500 ms for `DragReady`, it gives the drag up.
- The source must not inject a second release when the visit of the target ends there, and nothing of it may reach the target as input. So the source's capture swallows the emulated release of the button that the helper has already released.

## Interfaces

`lan-mouse-ipc`, requests of the helper:

```rust
/// Perry's file helper is ready, or (`None`) not any more. `port` is where it listens for
/// other devices, 0 if they cannot connect to it.
FilesReady(Option<u16>),
/// files are dragged and have been taken over: go to the other device with them
TakeDrag { drag: u64 },
/// it is none of files: nothing happens
LeaveDrag { drag: u64 },
/// the card is under the pointer: press the button
DragReady { drag: u64 },
/// the native drag runs
DragRuns { drag: u64 },
/// dropped or cancelled: nothing is held back for it any more
DragEnded { drag: u64 },
```

and events of the service:

```rust
/// where the file helpers of connected, allowed devices can be reached
FilesPeers(Vec<FilesPeer>),            // { fingerprint, addr: IpAddr, port: u16, name }
/// a button is held at the edge to this device
DragAtEdge { drag: u64, fingerprint: String },
/// a device comes over with a drag
DragArrived { drag: u64, fingerprint: String },
DragCancelled { drag: u64 },
```

Everything the helper injects carries `input_event::FILE_HELPER_MARK`, in `kCGEventSourceUserData` on macOS (posted at the HID or session tap) and in `dwExtraInfo` on Windows. It has 32 bits, because that is all a mouse hook of Windows gets of `dwExtraInfo` (measured on 2026-12-25; a keyboard hook gets all 64). The capture passes it on to the system and does not take it for the user's. `TakeDrag` is only followed after it has seen the marked release of the left button. Raw input on Windows (since v0.12.0) does not have the mark, so injected input is only taken from the hook.

`drag` is chosen at random by the source's service and is also the id of the offer.

Between the services: `0xF3, version u8, port u16` in answer to each announcement of the settings sync, so twice a second, only while the helper is ready (old versions skip it; without one for 2 s the helper counts as gone), and the discrete record `Drag { drag: u64, yours: bool }` in `input-stream` right after `Enter` (old versions skip records they don't know, but it is only sent to peers that have announced 0xF3).

Between the helpers: `file-transfer` over `peer-link`. The connection is made when both are ready and kept, so that an offer arrives before the pointer. Windows only dials and announces port 0, so that its firewall has nothing to ask; two Windows machines could not exchange files in the first version ([ADR 0015](0015-every-direction.md), 2026-12-29: with a firewall rule for one of them they can).

## On the target

| | macOS | Windows |
|---|---|---|
| Drag | `NSDraggingSession` with one `NSFilePromiseProvider` for each item | `DoDragDrop` on an own STA thread, `CFSTR_FILEDESCRIPTORW` and `CFSTR_FILECONTENTS` as `IStream`, `IDataObjectAsyncCapability` |
| Card | icon by type, name, "+2 more" | the same, through `IDragSourceHelper` |
| After the drop | placeholders at once, `NSProgress` published on them | Explorer's own progress; files appear one after the other |
| Programs that want finished files | copies, see below | `CF_HDROP` with copies, see below |

### Apps that only take files on the disk (2026-12-25)

Tried by the user: Finder took the files, other apps did not. Most apps ignore promises and ask for `public.file-url`, usually while the drag is still over them.

On macOS:

- Each promise also has a provider for `public.file-url`. macOS asks it when an app does, and makes that app wait. So **the copy starts before the drop, but only if an app asks**; Finder keeps getting promises. `NSFilePromiseProvider` has `setDataProvider:forTypes:` like `NSPasteboardItem`, though it is not documented; a type added in the documented way (`writableTypes`, `.promised`) is never asked for. Without that method everything is as before.
- All items are copied into `~/Library/Application Support/Perry/Dropped files/<number>/`. The drag stands still meanwhile, so for at most 300 MB and 10 s for all items together. More than that is only for promises.
- What is answered once stays for that drag, also "nothing". Before the drag runs nothing is given, as the service waits for that.
- Not dropped: the copies are removed, and the other device shows the transfer as cancelled. Dropped: they stay for 30 days, because many apps only remember where a file is, and longer if something in them was changed.
- If the target then redeems the promise after all, it gets a copy of the copy, as contents are sent only once.
- ADR 0007 had planned Downloads for this. That would need a permission in the middle of a drag, and would fill the folder with everything that is only passed on to an app.

On Windows, the same copies are offered as `CF_HDROP`, up to 300 MB in total, with two differences:

- **The drag does not stand still.** Many programs ask as soon as the drag comes over them, also those it only passes. The copying begins then, and the program waits at most 400 ms; if it is not done, it is told where the files will be (there are placeholders). When the button is released, the source (`QueryContinueDrag`) waits up to 10 s until everything is there, and only then the program gets the drop. If the copies fail, the drag is cancelled.
- **Explorer never sees `CF_HDROP`** (known by the process of the window under the pointer): it would wait for the copies and copy them once more, while it can save the streams itself and show progress. Any other program that reads the streams although there are copies gets them from the copies.

Not possible: programs that run as administrator (Windows keeps input and drags of others away from them), and programs that take no files at all.

## Files that are not on the disk yet (2026-12-25)

What other apps drag is often no file: a picture in a browser, an attachment, a mail, something in a zip folder. The other device needs names and sizes at once, so such files are first written to a folder of their own in `Dropped files`, and only then `TakeDrag` is sent. The folder is removed when the offer is over.

- The app writes them after the drop on the helper's window, for at most 10 s, while the user still holds the button. Letting go meanwhile ends it. If it fails or takes longer, nothing goes over; the drag is lost, as it was dropped.
- **macOS:** items with a promise are redeemed with `NSFilePromiseReceiver`. AppKit only allows that within a real drop, so no test covers it.
- **Windows:** `CFSTR_FILEDESCRIPTORW` with `CFSTR_FILECONTENTS` as memory, stream or storage, read within the drop. Names are cleaned like those from another device, so nothing is written outside of the folder. A program that says it has `CF_HDROP`, but only gives it after the drag (Chromium, for downloads), is asked on another thread after the drop has been answered. Files in the temporary folder are kept with hard links, as archive programs remove them after the drop.
- Text, windows and selections are left alone as before. A link from a browser on Windows is described as a `.url` file and goes over as one.
