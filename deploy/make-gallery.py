#!/usr/bin/env python3
"""Screenshot carousel for the README: thumbnails in assets/screenshots/thumbs, one page per
slide in docs/gallery, and (printed) the block that goes under "Screenshots" in README.md.
Add a screenshot to `slides`, then run: python3 deploy/make-gallery.py . (needs Pillow)."""
import os, sys
from PIL import Image
root = sys.argv[1]
slides = [
    ("desktop-with-widgets", "Desktop with widgets and wallpaper depth"),
    ("spotlight-search", "Spotlight search"),
    ("app-launcher", "Launcher: Classic"),
    ("launcher-slices", "Launcher: Slices"),
    ("launcher-spectrum", "Launcher: Spectrum"),
    ("launcher-deck", "Launcher: Deck"),
    ("notification-center", "Notification center"),
    ("wallpaper-selector", "Wallpaper selector"),
    ("clipboard", "Clipboard history"),
    ("keybinds", "Keybind viewer"),
    ("lockscreen", "Lock screen: Classic"),
    ("lockscreen-stencil", "Lock screen: Stencil"),
    ("lockscreen-sentence", "Lock screen: Sentence"),
    ("lockscreen-aperture", "Lock screen: Aperture"),
    ("lockscreen-tide", "Lock screen: Tide"),
    ("lockscreen-ink", "Lock screen: Ink"),
    ("lockscreen-fireflies", "Lock screen: Fireflies"),
    ("lockscreen-halftone", "Lock screen: Halftone"),
    ("lockscreen-rings", "Lock screen: Rings"),
]
n = len(slides)
shots = os.path.join(root, "assets/screenshots")
# Thumbnails: 16:9 crops, small JPEGs, so the strip loads fast.
for name, _ in slides:
    im = Image.open(os.path.join(shots, name + ".png")).convert("RGB")
    w, h = im.size
    tw, th = 240, 135
    s = max(tw / w, th / h)
    im = im.resize((round(w * s), round(h * s)), Image.LANCZOS)
    l, t = (im.width - tw) // 2, (im.height - th) // 2
    im.crop((l, t, l + tw, t + th)).save(os.path.join(shots, "thumbs", name + ".jpg"), quality=82, optimize=True)

def page(i):
    return "%02d.md" % (i + 1)

def strip(prefix_pages, prefix_assets, current):
    cells = []
    for k, (name, cap) in enumerate(slides):
        # The slide shown is the larger thumbnail.
        img = '<img src="%sthumbs/%s.jpg" width="%d" alt="%s" title="%s">' % (prefix_assets, name, 132 if k == current else 88, cap, cap)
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
        '<p align="center"><a href="%s"><img src="../../assets/screenshots/%s.png" alt="%s"></a></p>' % (page((i + 1) % n), name, cap),
        "",
        strip("", "../../assets/screenshots/", i),
        "",
    ]
    open(os.path.join(root, "docs/gallery", page(i)), "w").write("\n".join(body))

# The README's block: the first slide, its controls and the strip.
name, cap = slides[0]
print('<p align="center"><a href="docs/gallery/02.md"><img src="assets/screenshots/%s.png" alt="%s"></a></p>\n' % (name, cap))
print(nav("docs/gallery/", 0))
print()
print(strip("docs/gallery/", "assets/screenshots/", -1))
