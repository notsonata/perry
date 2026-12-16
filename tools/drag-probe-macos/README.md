# macOS drag probe

This terminal tool finds out on a real Mac what dragging files across the screen edge needs (ADR 0007, step 6): how a drag that the user holds is taken over at the edge, and how a drag goes on that only injected events hold. `../drag-probe-windows` is the same for the PC.

**Quit Perry first, on both machines.** After the probe ends your drag, macOS counts the button as released, and Perry would then move the pointer to the other machine.

## Build and run

```sh
cd tools/drag-probe-macos
cargo build
./target/debug/drag-probe-macos take-over --dry-run
```

`--dry-run` only says what a mode would do, and whether the permission is there. The terminal needs **Accessibility** (System Settings → Privacy & Security); without it `take-over` and `continue` say so and do nothing. Each run says in one line what you have to do, counts down 3 s, and ends with a block `RESULTS` to copy. Fill in the lines at its end by hand.

## A. Taking a drag over: `take-over`

Drag one or more files to the **left or right** edge and keep holding. After the beep move on for 2 s, then let go.

```sh
./target/debug/drag-probe-macos take-over                  # injected release over an own window
./target/debug/drag-probe-macos take-over --end escape     # injected Escape
./target/debug/drag-probe-macos take-over --real swallow   # your movement and release are dropped, as by Perry
```

Repeat the first one with several files and a folder, and with a picture from a browser and an attachment from Mail (files that are only promised). If the window is never entered, try `--visible`.

## B. Going on with a drag: `continue`

Hands off the mouse after the countdown. The probe opens a Finder window on a temporary folder, shows a card, presses in it, drags it there and drops it.

```sh
./target/debug/drag-probe-macos continue                   # three files into the folder
./target/debug/drag-probe-macos continue --files folder    # a folder with three files
./target/debug/drag-probe-macos continue --no-progress     # without an NSProgress for the files
./target/debug/drag-probe-macos continue --preallocate     # full size at once instead of growing
./target/debug/drag-probe-macos continue --target desktop  # point at an empty place of the desktop first
./target/debug/drag-probe-macos continue --end escape      # also: nowhere, edge
```

While the content comes (2 MB/s), look at the files, and click around in Finder once.

## What programs ask for: `hover`

Drag the card **yourself** over one program (Chrome, Discord, an editor), then press Escape. The list says which types were asked for. `--with-file` also offers the path of a small real file, as Finder does. If you drop the card, the program gets the made-up files. This mode injects nothing and needs no permission.

```sh
./target/debug/drag-probe-macos hover
./target/debug/drag-probe-macos hover --with-file
```

## What it does to the machine

- It injects mouse movement, one press and release of the left button, and Escape. Escape also reaches the program in front if no drag takes it.
- `take-over` ends your drag only after the drag entered the probe's own window, so your files are not dropped anywhere else. It shows their names and types, and never touches the files.
- `continue` and `hover` only offer made-up files called `Perry probe <number> ...`. The probe writes them where the target says, and removes exactly those at the end, also if you dropped them yourself.
- Everything ends after 30 s, with Ctrl+C, or on an error: the button is released, the windows are gone, the files and the temporary folder are removed. A watchdog thread ends the process if that hangs. Only `kill -9` skips this; then click once, and remove `$TMPDIR/perry-drag-probe-*`.

## Reading the results

- `NEVER (...)` is a result, too: the step did not happen.
- "Session" and "hardware" are the two states macOS keeps for a button (`CGEventSourceButtonState`).
- The drag pasteboard keeps what it was given. So only the first program that asks for a type appears in the list; use one run for each program. The drag system itself asks for some types at the start, before any program does, and these are counted for the program under the pointer.
- "Slowest answer of Finder" is the time Finder takes to list its windows for Accessibility. It shows whether Finder hangs, not whether copying is fast.
- If the window at the edge reports `draggingExited`, you moved out of it before the release; run it again.
