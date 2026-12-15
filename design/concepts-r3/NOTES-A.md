# Round 3, team A: geometric platypus mascot

Three directions for a chunky, flat-colour platypus built from rounded rectangles and circles. No seam, no two-tile motif. Overview: `overview-a.png`. Each folder has `mascot.svg`, `mark.svg`, `lockup.svg`, `app-icon.svg`, `menubar.svg`, `menubar-states.svg`, `tray-windows.svg` and `preview/` (with `sheet.png`).

Every mascot sits on its own rounded backdrop so it survives light and dark README themes. All eyes are solid dark circles of equal size with one highlight each, both looking the same way.

## R3-A-topside

**Concept.** Seen from directly above, the platypus is a computer mouse. The slate bill is the button zone, with a centre split and a jade scroll wheel; the cocoa body is the palm rest; the paddle tail hangs out of the bottom where the cable would be; four webbed feet poke out at the sides. The jade backdrop is the mouse mat.

**Why it is cute, why it fits.** Splayed feet and a stubby tail give it a pancake-flat baby-animal look. It is the only direction that says "peripheral" without any extra symbol: the animal is the device.

**States.** Idle: plain silhouette. Active: four short "click" ticks around the bill. Attention: dot badge at the top right, with a ring knocked out of the bill.

**Palette.** Cocoa: cocoa body, darker cocoa tail, slate bill and feet, jade scroll wheel and mat.

**Small-size risks.** This is the weakest glyph of the three. At 18 px the silhouette is a blob with four nubs, and it can read as a turtle or a beetle. The eyes had to be dropped from the glyph (with eye holes it looked like a skull and crossbones). The app icon holds to 32 px; at 16 px the scroll wheel disappears.

**Distance from Disney's Perry.** Brown and slate on jade, top-down view, no hat, no orange. One real problem found and fixed: in the first version the eyes sat below a wide dark bill, and the bill read as a cap or helmet on a face, which breaks the "no hat" rule in spirit. Fix: narrowed the bill, moved the eyes to the corners of the bill base so they overlap it, removed the cheeks and added webbed toes, so it reads as an animal seen from above. A slight helmet read remains at a glance; this is the direction's main weakness.

## R3-B-sixth-sense

**Concept.** A sitting platypus raises its bill toward the other computer and senses it. Three short arcs leave the bill tip. The bill and the arcs share one colour (jade) so the arcs read as part of the bill.

**Why it is cute, why it fits.** Round pale body, ivory belly, stubby feet, a blush, and a bill bigger than its head. Electroreception is a true platypus fact and a fair picture of what the app does: it reaches the other machine without a wire.

**States.** Idle: one arc. Active: three arcs. Attention: no arcs, dot badge where the arcs were.

**Palette.** Pine: pine backdrop, mist body, ivory belly, jade bill, tail, feet and arcs, pine eyes.

**Small-size risks.** The arcs are the same length and get shorter in angle as they move out, so they do not form the growing Wi-Fi fan, but at 18 px a head plus three arcs still reads as "speaker" or "signal" before "platypus". The idle glyph alone looks like a whistle. The three arcs sit 0.8 px apart at 1x and merge on non-Retina screens. The mark needs its pine badge, because a mist body vanishes on white.

**Distance from Disney's Perry.** Body is pale mist, not teal; the bill is the green part and nothing is orange or yellow, which is the reverse of that character's scheme. Eyes are dark dots. No hat, no tuft, plain tail. First version had a tube-shaped bill growing from the chest that read as an arm; reshaped into a tapered duck-style bill under the eyes. Not a Disney issue, but worth knowing.

## R3-C-peekaboo

**Concept.** The platypus lives under the menu bar. The bottom edge of the menu bar is the waterline. At rest the top of the head, two eyes and the wide bill peek over it. The app icon shows the same animal half in jade water, with the submerged body tinted through the water and the tail tip up behind.

**Why it is cute, why it fits.** A big-eyed head peeking over an edge is the cutest pose of the three and needs the fewest shapes. It gives the menu bar icon a story the user sees every day: Perry is here, Perry has dived over to the other computer, Perry needs you.

**States.** Idle: peeking head (dome, two eye holes, bill). Active: it has dived, leaving a ripple and three bubbles. Attention: it pops up 4 px higher, shoulders showing, with a dot badge.

**Palette.** Cocoa: cocoa body, slate bill, cream sky, jade water, pale jade bubbles and surface.

**Small-size risks.** The idle glyph is the strongest of the three at 18 px and 16 px: two eyes over a bar. The active glyph has no character in it, so on its own it reads as "bubbles"; it works as a change from idle rather than as a standalone icon. Whether "gone" is the right picture for the busiest state is a product question. The slate bill is close to dark backgrounds in the colour mark; the tray icon has a cream outline for that reason.

**Distance from Disney's Perry.** Brown animal, slate bill, front view, mostly under water. No teal body, no orange, no hat, no tuft, plain tail, round same-size eyes. The dark bill across the face can read as a scarf or a mask at a glance; it is not a spy motif, but if anyone sees a "bandit", lighten the bill to `#4B5563`.

## Ranking

1. **R3-C-peekaboo.** Cutest mascot, best small glyph, and the states tell a story. Furthest from the Disney character.
2. **R3-B-sixth-sense.** Good mascot and the most original idea, but the glyph leans on arcs that read as a generic signal.
3. **R3-A-topside.** Cleverest double read at large sizes, weakest glyph, and it carries a leftover helmet read.

A sensible mix: C as the mark and menu bar system, with B's raised-bill pose kept as a second mascot pose for the README.

## Notes for production

- Menu bar SVGs are filled paths (eye holes via `fill-rule="evenodd"`). The attention states of A and C use an SVG `mask` for the badge cut-out; flatten it when exporting the template PDF or PNG.
- Lockups use a system rounded sans stack (`SF Pro Rounded`, `ui-rounded`, fallbacks). Previews were rendered with the fallback on this machine; convert the text to outlines before shipping.
- Extra tints beyond the given palettes: darker and lighter cocoa (`#54392D`, `#8A6350`), lighter slate (`#4B5563`), darker and lighter jade (`#5E9C88`, `#A6D0C1`), darker mist (`#A3B5AB`), and the underwater body tint (`#6F8E7C`, `#5C7A6C`).
- Not tested on real hardware: only rendered previews on simulated light and dark bars.
