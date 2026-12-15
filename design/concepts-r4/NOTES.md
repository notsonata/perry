# Round 4: favicons and iconography

One character, drawn by hand as SVG and checked by eye at every step (rendered with `rsvg-convert`, viewed at 256 px and at true 64, 48, 32 and 16 px). Everything is in `overview.png`; rebuild it with `python3 _build/overview.py` from this folder. The script only renders and lays out the SVGs.

Palette: cocoa `#7A5544` (a little lighter than the earlier `#6B4A3A`, for contrast with the bill), slate bill `#2F3640`, jade `#78B4A0`, cream `#F1E6D6`, eyes `#1F2329`, blush `#E8937C`.

## Colour icons

| | File | What it is | Smallest size it holds |
| --- | --- | --- | --- |
| A | `A-tile-face/icon.svg` | The tile is Perry's head: two big eyes and a wide bill, nothing else. | 16 px |
| B | `B-loaf-face/icon.svg` | The whole head on a jade tile. | 16 px, softer than A |
| C | `C-lean-in/icon.svg` | Perry pokes in over the left edge of the screen. | 32 px; at 16 px it is a brown block and a dark bar |
| D | `D-whole-perry/icon.svg` | Full mascot: body, bill, tail, feet, belly. | 32 px; at 16 px the feet and belly turn to noise |

A is the pick for the favicon, app icon and the Windows tray. D is the mascot for the README and larger artwork.

- **A colourways:** `icon.svg` (slate bill), `icon-mint.svg` (jade bill), `icon-ivory.svg` (ivory head, jade bill, Pine palette). The ivory one reads as a frog or duck before a platypus.
- **A status faces:** `happy.svg`, `asleep.svg`, `worried.svg`. The closed-eye arcs are faint at 16 px, so these work from 32 px up; a 16 px tray version needs thicker arcs drawn for that size.
- **Exports of A:** `png/perry-<size>.png` (16 to 1024) and `png/favicon.ico` (16, 32, 48, 256).

## Menu bar glyph

`glyph/perry.svg`, `perry-paused.svg` (eye closed), `perry-attention.svg` (dot badge). Black on transparent, on a 36-unit grid for an 18 pt template image. Exports are `png/menubar-*.png` and `@2x`.

The glyphs use SVG `mask` for the eye and the badge cut-out; flatten them before making a template PDF.

## Tried and dropped

- **Front face as a menu bar glyph.** With the bill's arched top it read as a frowning face; with a flat top it read as a robot with a jaw. The side silhouette is the only mono form that read as an animal.
- **Head-only side glyph.** Read as a whistle or a webcam.
- **Top-down swimmer.** Fine at 256 px, a beetle at 32 px, and the bill covers the face.
- **Jade bill across the whole lower face.** Read as a surgical mask. The bill has to be narrow between the eyes and flare below them.

## Not done

Nothing is wired into the app (`perry-tray/src/icon.rs` still draws the two-screen placeholder), there is no `.icns`, and nothing was checked on a real menu bar or Windows taskbar.
