# Round 5: straight-line silhouette

One closed polygon, straight segments only, drawn from the proportions of the user's reference silhouette: a boxy loaf body, a flared tail standing on the back corner, two stub legs, and a blunt bill low on the front. The eye is a diamond. Every version was rendered with `rsvg-convert` and checked by eye at 200 px and at true 64, 32 and 16 px (`overview.png`).

- `outline.svg`: the mark, 3-unit stroke on a 48-unit grid, mitred corners. Black on transparent; recolour as needed.
- `solid.svg`: the same polygon filled, eye cut out. Use it at 16 px and for the menu bar template.
- `tile-pine-outline.svg`, `tile-pine-solid.svg`, `tile-ivory-outline.svg`, `tile-jade-solid.svg`: app icon and favicon tiles.
- `png/`: `perry-<size>.png` (pine tile; 16 px is the solid version, larger sizes the outline), `favicon.ico`, `menubar-18.png` and `menubar-36.png`.

Limits: the outline goes faint at 16 px, which is why the solid version exists. At a glance the shape can read as a pig or a mug with a spout. Colours, eye treatment and bill are not the reference's; the overall silhouette is.

Dropped on the way: invented polygon animals (side view read as a pig or turtle, head profile as a key, front face as a frog, top view as a gear), a notched bill drawn over the body (read as a fish), and a bill closed with a base line (read as a mug handle).
