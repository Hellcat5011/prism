#!/usr/bin/env python3
"""Screenshot carousel for the README: thumbnails in assets/screenshots/thumbs, one page per
slide in docs/gallery, and (printed) the block that goes under "Screenshots" in README.md.
Add a screenshot to `slides`, then run: python3 deploy/make-gallery.py . (needs Pillow)."""
import os, sys
from PIL import Image
root = sys.argv[1]
slides = [
    ("desktop-with-widgets.jpg", "Desktop: widgets, the Prism bar, synced lyrics"),
    ("bar-styles.png", "Bar styles: Classic, Prism, Halftone, Terminal, Constellation"),
    ("spotlight-search.jpg", "Spotlight search"),
    ("launcher-classic.jpg", "Launcher: Classic"),
    ("launcher-slices.jpg", "Launcher: Slices"),
    ("launcher-spectrum.jpg", "Launcher: Spectrum"),
    ("launcher-deck.jpg", "Launcher: Deck"),
    ("launcher-pixel.jpg", "Launcher: Pixel"),
    ("notification-center.jpg", "Control Centre"),
    ("calendar.jpg", "Calendar"),
    ("phone.jpg", "Phone"),
    ("settings.jpg", "Settings"),
    ("wallpaper-selector.jpg", "Wallpaper selector"),
    ("clipboard.jpg", "Clipboard history"),
    ("keybinds.jpg", "Keybind viewer"),
    ("power-cards.jpg", "Power menu: Floating Cards"),
    ("power-glide.jpg", "Power menu: Glide Bar"),
    ("power-split.jpg", "Power menu: Split Panel"),
    ("power-shutters.jpg", "Power menu: Shutters"),
    ("power-orbit.jpg", "Power menu: Orbit"),
    ("lockscreen.png", "Lock screen: Classic"),
    ("lockscreen-stencil.jpg", "Lock screen: Stencil"),
    ("lockscreen-sentence.jpg", "Lock screen: Sentence"),
    ("lockscreen-aperture.jpg", "Lock screen: Aperture"),
    ("lockscreen-tide.jpg", "Lock screen: Tide"),
    ("lockscreen-ink.jpg", "Lock screen: Ink"),
    ("lockscreen-fireflies.jpg", "Lock screen: Fireflies"),
    ("lockscreen-halftone.jpg", "Lock screen: Halftone"),
    ("lockscreen-rings.jpg", "Lock screen: Rings"),
]
n = len(slides)
shots = os.path.join(root, "assets/screenshots")
# Thumbnails: 16:9 crops, small JPEGs, so the strip loads fast.
os.makedirs(os.path.join(shots, "thumbs"), exist_ok=True)
for name, _ in slides:
    im = Image.open(os.path.join(shots, name)).convert("RGB")
    w, h = im.size
    tw, th = 240, 135
    s = max(tw / w, th / h)
    im = im.resize((round(w * s), round(h * s)), Image.LANCZOS)
    l, t = (im.width - tw) // 2, (im.height - th) // 2
    im.crop((l, t, l + tw, t + th)).save(os.path.join(shots, "thumbs", os.path.splitext(name)[0] + ".jpg"), quality=82, optimize=True)

def page(i):
    return "%02d.md" % (i + 1)

def strip(prefix_pages, prefix_assets, current):
    cells = []
    for k, (name, cap) in enumerate(slides):
        # The slide shown is the larger thumbnail.
        img = '<img src="%sthumbs/%s.jpg" width="%d" alt="%s" title="%s">' % (prefix_assets, os.path.splitext(name)[0], 132 if k == current else 88, cap, cap)
        cells.append('<a href="%s%s">%s</a>' % (prefix_pages, page(k), img))
    return '<p align="center">\n' + "\n".join(cells) + "\n</p>"

def nav(prefix_pages, i, extra=""):
    prev, nxt = (i - 1) % n, (i + 1) % n
    return ('<p align="center"><a href="%s%s">◀ Previous</a> &nbsp;·&nbsp; <b>%d / %d</b> &nbsp;·&nbsp; %s &nbsp;·&nbsp; <a href="%s%s">Next ▶</a>%s</p>'
            % (prefix_pages, page(prev), i + 1, n, slides[i][1], prefix_pages, page(nxt), extra))

for i, (name, cap) in enumerate(slides):
    body = [
        "<!-- Made by deploy/make-gallery.py: a slide of the README's screenshot carousel. -->",
        '<p align="center"><a href="../../README.md#-screenshots">⌂ Back to the README</a></p>',
        "",
        nav("", i),
        "",
        '<p align="center"><a href="%s"><img src="../../assets/screenshots/%s" alt="%s"></a></p>' % (page((i + 1) % n), name, cap),
        "",
        strip("", "../../assets/screenshots/", i),
        "",
    ]
    open(os.path.join(root, "docs/gallery", page(i)), "w").write("\n".join(body))

# The README's block: the first slide, its controls and the strip.
name, cap = slides[0]
print('<p align="center"><a href="docs/gallery/02.md"><img src="assets/screenshots/%s" alt="%s"></a></p>\n' % (name, cap))
print(nav("docs/gallery/", 0))
print()
print(strip("docs/gallery/", "assets/screenshots/", -1))
