# Windows drag probe

This terminal tool finds out on a real PC what dragging files across the screen edge needs (ADR 0007, step 6): how a drag that the user holds is taken over at the edge, and how a drag goes on that only injected input holds. `../drag-probe-macos` is the same for the Mac.

**Quit Perry first, on both machines.** After the probe ends your drag, Windows counts the button as released, and Perry would then move the pointer to the other machine.

## Build and run

In a normal terminal, **not as administrator** (Windows would let no drag in from Explorer; the probe then refuses to start):

```powershell
cd tools\drag-probe-windows
cargo build
.\target\debug\drag-probe-windows.exe take-over --dry-run
```

`--dry-run` only says what a mode would do. Each run says in one line what you have to do, counts down 3 s, and ends with a block `RESULTS` to copy. Fill in the lines at its end by hand.

## A. Taking a drag over: `take-over`

Drag one or more files to the **left or right** edge and keep holding. After the beep move on for 2 s, then let go. Avoid the top of the screen: some builds of Windows 11 show a tray for sharing there.

```powershell
.\target\debug\drag-probe-windows.exe take-over                  # injected release over an own window
.\target\debug\drag-probe-windows.exe take-over --end escape     # injected Escape
.\target\debug\drag-probe-windows.exe take-over --real swallow   # your movement and release are dropped, as by Perry
```

Repeat the first one with several files and a folder, and with a picture from a browser and an attachment from a mail program (files that are only promised). If the window is never entered, try `--visible`.

## B. Going on with a drag: `continue`

Hands off the mouse after the countdown. The probe opens an Explorer window on a temporary folder, shows a card, presses in it, drags it there and drops it.

```powershell
.\target\debug\drag-probe-windows.exe continue                   # three files into the folder
.\target\debug\drag-probe-windows.exe continue --files folder    # a folder with three files
.\target\debug\drag-probe-windows.exe continue --no-async        # Explorer may not work in the background
.\target\debug\drag-probe-windows.exe continue --target desktop  # point at an empty place of the desktop first
.\target\debug\drag-probe-windows.exe continue --end escape      # also: query, nowhere, edge
```

While the content comes (2 MB/s), look at the files and at the progress window, and click around in Explorer once.

## What programs ask for: `hover`

Drag the card **yourself** over Chrome, Discord and an editor, then press Escape. The list says which program asked for which format. `--with-file` also offers the path of a small real file (`CF_HDROP`), as Explorer does. If you drop the card, the program gets the made-up files.

```powershell
.\target\debug\drag-probe-windows.exe hover
.\target\debug\drag-probe-windows.exe hover --with-file
```

## What it does to the machine

- It injects mouse movement, one press and release of the left button, and Escape. Escape also reaches the program in front if no drag takes it.
- `take-over` ends your drag only after the drag entered the probe's own window, so your files are not dropped anywhere else. It shows their names, and never touches the files or asks for their contents.
- `continue` and `hover` only offer made-up files called `Perry probe <number> ...`. What lands in the temporary folder or on the desktop is removed at the end. What you drop into another program yourself stays there.
- Everything ends after 30 s, with Ctrl+C, or on an error: the button is released, the windows are gone, the files and the temporary folder are removed. A watchdog thread ends the process if that hangs. Only a kill from the Task Manager skips this; then click once, and remove `%TEMP%\perry-drag-probe-*`.
- Explorer may open the folder as a tab in one of your windows. The probe says so and leaves that window alone.

## Reading the results

- `NEVER (...)` is a result, too: the step did not happen.
- The "hints from outside" are not documented by Microsoft: the window class that has the mouse, the shell's window for the image, and `EVENT_OBJECT_DRAGSTART`. "The source's drag loop is gone" relies on the first one, so it means nothing if that hint never appeared.
- "Slowest answer of the target window" is the time for an empty message. It shows whether the window hangs, not whether copying is fast.
- If the window at the edge reports `DragLeave`, you moved out of it before the release; run it again.
- Injected movement is absolute here, while Perry injects relative movement.
