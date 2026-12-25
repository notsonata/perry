# Perry — Platypus Icon Pack
- **Idea:** One 22-vertex straight-line platypus silhouette in side profile (flat bill, low angular back, grounded stance, paddle tail).
- **Menu bar states:** Outline for idle (local machine), solid silhouette for active (controlling remote), outline with `!` for attention.
- **Windows tray:** Warm Bone fill with a Deep Ink outer contour—reads as a crisp outline on light taskbars and a solid mark on dark ones.
- **Colours:** Deep River Slate (`#252A33` to `#14171C`), Warm Bone (`#F4F0E8`), Deep Ink (`#181B20`); pure `#000000` for macOS template icons.
- **Dropped:** Top-down/diagonal silhouettes (read as bottle or lizard), head-only bust (read as duck), kamon/C-curve rings (too abstract at 16px).
- **Dropped:** Legless waterline profiles (read like a car or hat in 18px outline) and doubled background feet (mush at 16px).

## Menu bar and taskbar since 2026-12-25

The outline was thin and half as tall as the icons next to it, and hardly visible when stopped. The menu bar and the Windows taskbar now show a tile with the platypus cut out, as in the app icon: solid when running, with an arrow badge while controlling the other computer, with `!` when it needs attention, hollow when stopped. The platypus is stretched upwards a little so that it holds up at this size. It is drawn in `perry-tray/src/icon.rs`; `menubar-tile.png` shows it. The `menubar-*.svg`, `menubar-*-18/36.png` and `tray-*.png` files are the first version.
