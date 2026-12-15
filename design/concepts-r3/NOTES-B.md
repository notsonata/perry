# Round 3, team B: mascot directions D, E, F

Three stylized geometric platypus mascots. No seam, no two-tile motif. Every shape is a rounded rectangle, circle or pill, plus one egg path and one zigzag in E. Flat fills throughout; the only gradients are the resin keycap in D and the app-icon backgrounds.

Open `overview-b.png` for all three, or `<slug>/preview/sheet.png` for one direction (mascot, app icon, mark on light and dark, lockup, menu bar states at 8x/2x/1x on light and dark, Windows tray at 8x/2x/1x on light and dark, app icon at 128/64/32/16).

Shared character rules: brown body, dark slate bill with two small nostril dots, plain paddle tail in a darker brown, two identical solid dark round eyes with one highlight each on the same side. No hat, no tuft, no eyelids, no tail pattern.

## R3-D-artisan

**Concept.** A chunky platypus sitting on a glossy jade resin keycap, like a sculpted artisan keycap. The mark is the same face as the legend on a flat keycap.

**Why it is cute.** The body is almost a square with fully rounded corners, the head and body are one shape, and the bill is nearly as wide as the whole animal. Stub arms, flat feet and a cream belly patch give it a toy-figurine look. The keycap works as a little pedestal.

**Why it fits Perry.** The keycap says "keyboard" without any explanation, and the keyboard-enthusiast audience is exactly who installs a software KVM. The keycap also gives every small asset a ready-made container.

**States.** Idle: keycap outline with the head and bill inside. Active: the key is pressed, so the keycap is solid and the face is cut out of it. Attention: idle plus a dot badge top right, with a clear ring cut around it. Idle versus active is a full outline/solid inversion, the strongest state change of the three directions.

**Palette.** Cocoa: cocoa body, cream belly, slate bill and eyes, jade keycap. App icon on a slate squircle; mascot on a cream disc.

**Small-size risks.**
- At 18 px the face inside the keycap is a soft blob with two eye holes. It reads as "creature on a key", not specifically as a platypus.
- At 16 px in the tray the eyes are one pixel each. Head and bill still separate by colour.
- The slate bill on a cocoa head can read as a moustache from far away. The nostril dots and making the bill wider than the head help at 128 px and above; below that the risk remains.
- The resin look is a gradient plus gloss streaks. It is not truly translucent, and the gloss vanishes under 64 px.
- The app icon breaks the frame at the top (the head sits about 30 px above the squircle). macOS allows this, but Windows tile renderers crop to the square.

**Distance from Disney's Perry.** Brown, not teal. Slate bill and feet, not orange or yellow. No hat. Eyes are small solid dark dots, wide open, both with the highlight on the same side. Tail is a plain flat pill with no cross-hatching. Front-facing seated toy pose on a keycap, no spy props. Nothing in common beyond "platypus". Verdict: clear.

## R3-E-puggle

**Concept.** A baby platypus (a puggle) peeking over the rim of its eggshell with two paws on the edge. The menu bar tells the hatching story.

**Why it is cute.** It is the roundest of the three: one jellybean shape for head and body, big eyes set low and wide, a wide bill, tiny paws gripping the shell. The peeking pose is an established "baby animal" picture, and the cream shell gives the brown body a light base to sit in.

**Why it fits Perry.** The link to the product is loose: the egg says platypus, not peripherals. What it gives is the best state story, because the three states are three moments of one event rather than three decorations of one glyph.

**States.** Idle: a smooth egg outline with a small bill bump poking through the side. Active: the puggle is out, head and bill above a solid zigzag shell. Attention: the egg with a crack across it plus a dot badge. The three silhouettes differ in shape, not just in fill.

**Palette.** Cocoa: cocoa body, slate bill, cream shell. Jade is used as the background (app icon squircle, mark disc, tray disc), which is more than an accent. The cream shell needs that jade behind it: on a white page or a light taskbar the shell would disappear without it.

**Small-size risks.**
- The idle egg with its bill bump can read as a key tag or a magnifier at 18 px. This is the weakest glyph in the set, and it is the one on screen most of the time.
- The active glyph reads as "hatching chick". Cute and clear, but more bird than platypus.
- The attention glyph is busy at 1x: crack, bump and badge sit within a few pixels of each other.
- The tail peeking up on the right can read as a waving arm.
- Because the mark needs the jade disc, there is no free-standing version of the mark for light backgrounds.

**Distance from Disney's Perry.** Brown body, slate bill, cream shell. Nothing on the head: I considered a shell cap and dropped it because it would read as a hat. Eyes are solid dark, fully open, matching. Plain tail. Baby proportions and the egg are a different idea from an adult secret agent. The jade background is green, but it is the backdrop, not the body. Verdict: clear.

`mascot-standalone.svg` is an extra: the same puggle without the shell (belly and feet visible), for places where the egg is not wanted.

## R3-F-assembly

**Concept.** The platypus is built from peripherals with small gaps between the pieces: a trackpad slab for the body, a mouse for the bill, four keycaps for the feet, a flat paddle for the tail. Two eyes on the trackpad make it a creature.

**Why it is cute.** A big pale box with two eyes near one end and four tiny keycap feet has a toy-robot or toy-animal look. The feet in a row are the best single detail: they read as feet and as a keyboard row at once.

**Why it fits Perry.** It is the most literal picture of the product: several peripherals combined into one thing. The gaps are the idea, and closing them is the state change.

**States.** Idle: tail, body, bill and two feet as separate pieces with gaps. Active: the pieces snap together into one silhouette. Attention: idle plus a dot badge. One eye hole stays in all states.

**Palette.** Pine: ivory body, jade bill, darker jade tail, mist keycaps, pine eyes, all on a pine ground. The ivory body needs the pine ground behind it, so mark and tray icon sit on a pine tile.

**Small-size risks.**
- It reads as "cute robot" or "turtle" before "platypus". The bill is a detached oval and the body is a box, so the animal is the least recognisable of the three.
- The menu bar glyph is wide and low, about 11 px tall in an 18 px box, so it looks smaller than neighbouring icons.
- Idle versus active is a difference of 1 px gaps at 1x. It is visible at 2x and weak at 1x.
- In the tray the pine tile nearly disappears on a dark taskbar. The pieces still show, but the icon loses its outline.
- The scroll wheel and the trackpad hairline disappear under 128 px, so the "these are peripherals" reading goes with them and only a boxy animal remains.
- The app icon breaks the frame on the right (the bill pokes out about 30 px).

**Distance from Disney's Perry.** The body is ivory, not teal; the bill is jade, not orange. No hat, no tuft, plain tail, matching solid eyes. The construction-toy look is far from the character. The palette is green overall, but the green is the ground and the bill, and the combination teal-body-plus-orange-bill does not occur. Verdict: clear.

## Ranking

1. **R3-D-artisan.** Best balance: a clearly cute character, an obvious keyboard link, and the only menu bar glyph whose states are unmistakable at 1x. The keycap doubles as the container for every small size.
2. **R3-E-puggle.** The cutest mascot and the nicest story, and the best README or website illustration. It loses on the idle glyph, which is the one people see all day, and on its weak link to the product.
3. **R3-F-assembly.** The smartest idea and the most "Perry", but the least cute and the weakest at small sizes. Worth keeping as a secondary illustration (an "assembled from your peripherals" graphic) even if another direction wins.

A possible combination: D for the icon system, with E's puggle as the mascot illustration for the README. The two share the same face, colours and proportions.

## Build notes

- All SVGs are generated; menu bar files paint pure black on transparent. The `#fff` that appears in their source is inside `<mask>` elements only (mask luminance), never painted.
- Lockups use a rounded system sans stack (`ui-rounded`, SF Rounded, Arial Rounded, then system-ui), weight 700. Previews were rendered with SF Rounded on macOS; on Windows the text falls back to Segoe UI, so outline the text before shipping a lockup.
- Tints outside the two palettes: `#563A2D` (dark cocoa for tail and arms), `#5C9A86` and lighter/darker jade steps for the keycap, `#DCCDB6` (inner shell), `#56606E` (nostrils).
