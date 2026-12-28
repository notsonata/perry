# ADR 0014: How three or more devices stand

- **Status:** Accepted (2026-12-29). Not yet tried with a third device.
- **Asked for:** "what if I want my MacBook left, desktop right, and then the right of desktop is another desktop", "an infinite grid" (2026-12-29).
- **Context:** Each computer had one device per side in its own list, and the grid of [ADR 0005](0005-menu-and-settings-window.md) was a plus with four places. A third computer behind the second one could not be shown, and had to be entered on the second one by hand.

## Decision

1. **A grid without an end.** A device can stand in any cell. Cells are counted from this computer, which is at (0, 0): `cell = [columns to the right, rows below]` in `config.toml`. `position` is still written and is enough for a device right beside this one, so older files keep working.
2. **An edge leads to the nearest device straight in that direction,** across empty cells. Devices that nobody could reach that way are moved together. The window only offers cells beside another device.
3. **Each computer only captures at the edges that lead somewhere from it.** The pointer goes from the first computer to the third through the second one, which passes the input on. Nothing in the capture or the protocol of the input had to be changed for that: input that comes from another device crosses edges like that of the own mouse. So the one in the middle has to be on, and its modifier and scroll settings also apply to what goes on from it.
4. **It is set once.** The devices tell each other how they stand over the encrypted connections that are there anyway (`src/shared_layout.rs`). The latest change by the user wins. It is taken over by the others when they are connected, also later. Each one finds itself by its certificate and counts from there.
5. **What is not taken over:**
   - Only allowed devices are heard and told.
   - Whether this computer controls the one that sent the arrangement stays as it was decided here.
   - A device that is new here is added, but whether it may control this computer is still asked, on both sides, once for each pair.
   - An arrangement in which this computer has no place is ignored.
   - Devices that the sender does not know stay, and make room.
6. **All devices in use are connected at once,** not only when the pointer goes there, so that these questions come while the user sets things up.

## Left out

- Screens of different heights and several screens per computer. A cell is a computer.
- A way around a computer that is off.
- Dragging files to a computer that is not right beside this one.

## Risks

- An allowed device can add a device here and have the pointer go there. It has to be allowed to begin with, and could already control this computer.
- Two devices changed at the same time: the later change wins as a whole, by the clocks of the computers.
