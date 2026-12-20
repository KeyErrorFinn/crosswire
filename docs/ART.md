# Look and artwork

Crosswire is studio hardware, drawn flat: charcoal panels, sticker-style drawings of the things you wear and hold,
and amber patch leads from the Patch logo. The interface is plain HTML and CSS (`ui/`, `phone-web/`); the drawings
are SVG files next to it. Two pictures are photos instead: the patch bay behind the header and the "Connect to a PC"
picture.

## Design language

| Element | How it looks | Where |
|---|---|---|
| Main action, selection | Amber `#F0B34D` from the logo, with dark ink | `--amber`, `.btn.primary`, `.scene.on`, `.role:has(:checked)` |
| Send | Orange `#EC7A3F` and an arrow going out (up and right) | `--send`, `#i-send` |
| Receive | Steel blue `#6FA3CC` and an arrow coming in (down and left) | `--play`, `#i-receive` |
| Direction on a stream | A round badge with the arrow on the stream's drawing; on the phone, "To PC" / "From PC" | `.route-art::after`, `.dir` |
| Readings | Monospace on a dark display, in both themes (meters, PIN, phone code, live numbers) | `--display`, `.route-live`, `.pin-digits`, `.stat` |
| Drawings | Flat sticker-style SVG on a flat plate; greyed out when a stream is off | `--spot`, `.route-art`, `.role-art` |
| Photos | A plain, dark, warm patch-bay photo, faded out under the app name | `.topbar::before`, `.band`, `.nearby-art` |
| Headings | Barlow Semi Condensed 600/700, bundled (SIL OFL) | `--head`, `fonts/` |
| Body | Segoe UI (PC), the system font (phone) | `--font` |

Avoid anything that reads as generated or as a template: painterly or illustrated-realistic pictures, cinematic lighting, glows,
glass blur, violet-to-cyan gradients, pulsing rings, emoji icons and tracked capitals.

## The drawings

Style: solid fills only (no gradients, filters, shadows or textures), a dark outline `#16181A` of one weight and a
cream sticker border `#EEE6D4` around each object so it reads on dark and light, rounded geometric shapes, few
details, and amber patch leads where something connects. Palette: charcoal `#222624`, ink `#16181A`, graphite
`#3A3F3C`, greys `#6E7470` and `#A9AEAA`, cream `#EEE6D4`, amber `#F0B34D` and `#C98A1E`, orange `#EC7A3F` (send), steel
blue `#6FA3CC` (receive). No text, digits or real product shapes.

| File | Shown | viewBox |
|---|---|---|
| `tile-lend`, `tile-borrow`, `tile-phone` | The three set-up tiles on the PC | 320 x 200 |
| `obj-headphones`, `obj-mic`, `obj-webcam` | Each stream (PC), the three uses (phone), settings checks | 64 x 64 |
| `dev-pc`, `dev-phone` | Nearby and connected devices | 64 x 64 |
| `hero-wait`, `hero-phone` | The "Wait for the other PC" and "Connect your phone" panes | 480 x 240 |
| `logo.webp` (PC only) | About, in settings; made from `assets/logo.png` | 128 x 128 |

The phone app only carries the drawings it uses (`phone-web/art/`).

## The photos

| File | Shown | Size |
|---|---|---|
| `band.webp` (PC and phone) | Behind the right of the PC title bar and the phone header, masked out before the name | 1200 x 400 |
| `hero-nearby.webp` (PC only) | The "Connect to the other PC" pane | 960 x 640 |

They should look like an ordinary photo of a patch bay with amber leads: eye-level, plain light, some clutter, no
glow, no depth-of-field show, no readable text or brand. Graded darker and warmer so they sit under the interface
(brightness about 0.62, contrast 1.08, red up 8%, blue down 10%), saved as WebP at quality 80.

## Where they came from

The art direction (subjects, palette, construction, sizes, what to avoid) was written for this project, and the
drawings were written as SVG code by Codex (`gpt-6.2-sol`), then checked on dark and light backgrounds and at 40 px.
No existing artwork, photograph, product design or logo was used for them. The two photos were made with an image
model through Codex (`gpt-6.2-sol`), asked for a plain everyday photo rather than a polished one, then graded here;
they show no real place, person or product. History: a first set of painted pictures looked generated and was dropped;
SVG versions of the header and the "Connect to a PC" picture were tried twice and replaced by the photos.

## Adding or changing a drawing

1. Match the style above. Say in the pull request where it came from (drawn by you, or written by a tool, and which),
   and don't trace anyone else's artwork or a real product.
2. Keep drawings SVG, hand-tidy (no editor metadata), under about 12 KB; keep photos WebP, graded as above, under
   about 150 KB. `scripts/check-rules.py` refuses any picture over
   1 MB.
3. If the phone uses it, put a copy in `phone-web/art/` too.
4. Check dark and light, a narrow and a wide window, and the phone at about 360 px wide.
