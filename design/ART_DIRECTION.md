# Perry art direction (concept stage)

## Brand idea

Perry makes two computers behave like one desk: one keyboard, one pointer, no visible join. The identity should show that single thing spanning two places, drawn with the calm precision of a good system utility. It never borrows from either platform's logo, and it has no mascot.

Shared rules across all six directions:

- **Pointer:** a tailless "kite" arrow (tip, two wings, notch). It holds up at 16 px better than a classic cursor with a tail.
- **Menu bar states:** idle is the plain glyph, active is a heavier or filled version of it, attention is the idle glyph with a solid dot badge cut into the lower right corner. No state depends on colour.
- **Wordmark:** system sans, semibold, ink `#1B1F27` on light and `#F4F5F7` on dark. Placeholder until a direction is chosen.

All six side by side: `concepts/overview.png`. Per direction: `concepts/<nn>-<slug>/preview/sheet.png` (app icon, mark on light and dark, menu bar states at 1x, 2x and 8x zoom, tray at 16 and 32 px).

## Directions

### 01 Seam (Edge Crossing) — `concepts/01-edge-crossing/`

- **Concept:** a tile cut in two by a thin vertical slit, the edge where the screens meet. One pointer lies across it: the body on one side, a wing already on the other.
- **Why it fits:** it draws the product's defining moment, and the app icon body itself becomes the two screens.
- **Risks:** the idle menu bar glyph (split pointer with two seam ticks) is the weakest of the set at 1x; it reads well at 2x. A pointer on a tile is a common idea, so the slit has to stay prominent to keep it ours.
- **Palette:** indigo `#5B5BF0` (near screen), deep indigo `#3D39B5` (far screen), white `#FFFFFF` (pointer), mint `#7FF0D2` (the part that has crossed).
- **States:** idle = split pointer with seam ticks. Active = the full split tile, solid, with the pointer cut out. Attention = idle with badge.

### 02 Span (Bridge) — `concepts/02-bridge/`

- **Concept:** a smaller and a larger screen outline with one pointer sitting across the gap between them.
- **Why it fits:** the most literal picture of the product, and a direct step up from the current placeholder.
- **Risks:** at 16 to 18 px the two rounded outlines read as a chain-link icon, and the pointer hides most of the inner edges. Generic "multi-display" feel, least ownable.
- **Palette:** steel blue `#3B82C4` (screens), amber `#F59E0B` (pointer), navy `#17344F` (icon body), sky `#8CCBF7` (screens on dark).
- **States:** idle = two outlines and pointer. Active = the far screen fills solid. Attention = idle with badge.

### 03 Keycap (Keycap P) — `concepts/03-keycap-p/`

- **Concept:** one keycap whose legend is a P in two parts: a text caret for the stem and a separate bowl.
- **Why it fits:** "peripherals" in one object. The two-part P carries the "two things acting as one" idea, and the app icon squircle is the key itself.
- **Risks:** a P in a rounded square can recall a parking sign. The keycap depth, the split P and avoiding blue keep it apart; never ship it flat blue. It says "keyboard" more than "pointer".
- **Palette:** graphite `#363B46` / `#1D2026` (key face and base), cream `#F4EFE6` (bowl, and the key in the app icon), vermilion `#FF6A3D` (caret).
- **States:** idle = outlined key with a thicker bottom edge. Active = key pressed: solid, legend cut out and moved down 1 px. Attention = idle with badge.

### 04 Orbit (Loop) — `concepts/04-loop/`

- **Concept:** the pointer's route as one line: it leaves one machine (the dot at the foot), circles the other (the dot in the bowl) and stops just short of closing. The route spells P. "Peri" means around.
- **Why it fits:** elegant, calm, and the name is built into the shape.
- **Risks:** a round bowl with a dot can recall a map pin, most of all in the filled active state. A circle-plus-stem P has been used by other brands (Patreon's former mark); ours is a line with two nodes, but check before adopting.
- **Palette:** violet `#7C5CFF` (route), peach `#FF8A4C` (machines), plum `#3D2A6B` (icon body), lavender white `#F1EDFF` (route on dark).
- **States:** idle = route and two dots. Active = bowl filled solid. Attention = idle with badge.

### 05 Interlock (Merged P) — `concepts/05-merged-p/`

- **Concept:** two corner brackets, the top-left corner of one screen and the bottom-right corner of another, meet without touching and read as a heavy P.
- **Why it fits:** two parts, one letter; a sturdy shape that survives any size.
- **Risks:** the open top-right corner makes some people read "r" plus "J" before "P". It does not mention pointer or keyboard at all. Two-tone bracket monograms are common.
- **Palette:** teal `#0FA596` (first bracket), amber `#F59E0B` (second bracket), near-white `#FFFFFF` to `#E3E8EF` (icon body).
- **States:** idle = 2-unit strokes. Active = 3-unit strokes, gaps almost closed. Attention = idle with badge. The idle to active change is the subtlest of the set.

### 06 Overlap — `concepts/06-overlap/`

- **Concept:** two rounded squares overlap on the diagonal, and the pointer lives in the part they share.
- **Why it fits:** shared space between two machines, stated simply. A pleasant app icon.
- **Risks:** the highest resemblance risk. At 18 px the pointer cannot survive, and what is left is the standard "copy" or "intersect" glyph. In colour, two overlapping translucent shapes are a very common logo pattern.
- **Palette:** indigo `#6366F1`, coral `#FB7185`, deep violet `#2E1F6B` (shared area), white `#FFFFFF` (pointer).
- **States:** idle = two outlines with the shared square solid. Active = both squares solid with the shared square cut out. Attention = idle with badge.

## Ranking

1. **03 Keycap.** The clearest and crispest at 16 and 18 px, with the best state change (the key presses) and an app icon nobody else has. Fix needed: confirm the parking-sign reading is gone in user testing.
2. **01 Seam.** Tells the product story best and has the strongest colour mark and app icon. It loses first place only on its idle menu bar glyph at 1x.
3. **04 Orbit.** The most graceful mark and a good wordmark companion. Needs a resemblance check and a less pin-like active state.
4. **05 Interlock.** Robust, but it says nothing about input devices and the P is not instant.
5. **02 Span.** Honest but generic, and it reads as a link icon when small.
6. **06 Overlap.** Nice at large sizes, not ownable at small ones.

A hybrid is worth one more round: Seam as the app icon and colour mark, with Keycap's rule of "solid chip when active" (Seam already works this way).

## Files per direction

`mark.svg`, `lockup.svg`, `app-icon.svg` (1024), `menubar.svg` (18, template), `menubar-states.svg` (66 × 18: idle, active, attention), `tray-windows.svg` (16), and `preview/` with PNG renders made by `rsvg-convert`.
