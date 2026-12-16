# ADR 0008: Dragging files from one machine to the other

- **Status:** Accepted (2026-12-16). Being built.
- **Context:** [ADR 0007](0007-sound-camera-files.md), step 2. The user wants to drag files across the edge where the other device is, see a placeholder at once, and have them uploaded when they are dropped. What each system can do was tried with `tools/drag-probe-*`, see there.

## Decision

1. **One helper process, `perry --files`,** started by the app while "Drag files between devices" is on. It owns everything about files: its nearly invisible windows, the native drag, and the connection for the contents (`peer-link`, `file-transfer`). So no contents and no paths ever pass through the app, the service or their interfaces. If it crashes, input goes on. Its main thread runs the system's event loop, a tokio runtime runs the network.
2. **It talks to the service over `lan-mouse-ipc`** like the window does, and to the app over stdin and stdout (one JSON value per line) about switches, progress and errors. What goes over `lan-mouse-ipc` is harmless if another local program sends it: no names, no paths, only "there is a drag".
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
- **Cancelling:** Escape on either keyboard, the end of the visit, a lost connection, or the helper. The service sends `DragCancelled`, waits for `DragEnded` (at most 200 ms) and only then releases the button, so that nothing is dropped by accident. On Windows the source cancels through `QueryContinueDrag`, as injected Escape does not.
- **Back over the edge** with the drag: not in the first version, the pointer stays on the target while the button is held.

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

`drag` is chosen at random by the source's service and is also the id of the offer.

Between the services: `0xF3, version u8, port u16` next to every ping, only while the helper is ready (old versions skip it), and the discrete record `Drag { drag: u64 }` in `input-stream` right after `Enter` (old versions skip records they don't know, but it is only sent to peers that have announced 0xF3).

Between the helpers: `file-transfer` over `peer-link`. The connection is made when both are ready and kept, so that an offer arrives before the pointer. Windows only dials and announces port 0, so that its firewall has nothing to ask; two Windows machines cannot exchange files in the first version.

## On the target

| | macOS | Windows |
|---|---|---|
| Drag | `NSDraggingSession` with one `NSFilePromiseProvider` for each item | `DoDragDrop` on an own STA thread, `CFSTR_FILEDESCRIPTORW` and `CFSTR_FILECONTENTS` as `IStream`, `IDataObjectAsyncCapability` |
| Card | icon by type, name, "+2 more" | the same, through `IDragSourceHelper` |
| After the drop | placeholders at once, `NSProgress` published on them | Explorer's own progress; files appear one after the other |
| Programs that want finished files | not served in the first version | not served in the first version |
