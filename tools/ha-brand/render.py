#!/usr/bin/env python3
"""Draw Cassist's icon and logo for Home Assistant.

The drawing is a simple form of the tide and sun in
receiver/presentation/receiver.mjs, which was made for this project, in
its colours, with the crest and the swell made brighter. Nothing else is used but the word "Cassist" in Liberation Sans
Bold; the images hold its pixels, not the font.

    tools/ha-brand/render.py OUTPUT-FOLDER [SVG-FOLDER]

Needs /usr/bin/chromium, /usr/bin/magick and that font. Other versions of them can give
slightly different pixels, so look at the result before it is committed.
"""

import subprocess
import sys
import tempfile
from pathlib import Path

NIGHT, PAPER, SUN, CREST, MINT, SWELL = "#141b1f", "#fff3df", "#f5bf80", "#e0a45f", "#b5e3de", "#7fb3ae"


def mark(dark):
    """A disc of 256 units. On a dark page it needs an edge of its own."""
    edge = f'<circle cx="128" cy="128" r="122" fill="none" stroke="{SWELL}" stroke-width="8"/>' if dark else ""
    return f"""
<clipPath id="disc"><circle cx="128" cy="128" r="{118 if dark else 126}"/></clipPath>
<circle cx="128" cy="128" r="{122 if dark else 126}" fill="{NIGHT}"/>
<g clip-path="url(#disc)" fill="none" stroke-width="13">
<circle cx="167" cy="66" r="25" fill="{SUN}"/>
<path d="M-6 125Q62 154 122 120T262 122" stroke="{CREST}"/>
<path d="M-6 171Q70 155 140 168T262 167" stroke="{MINT}"/>
<path d="M-6 206Q70 190 140 203T262 202" stroke="{SWELL}"/>
</g>{edge}"""


def icon(dark):
    return 256, 256, mark(dark)


def logo(dark):
    word = (f'<text x="286" y="173" font-family="Liberation Sans" font-weight="700" font-size="128" '
            f'fill="{PAPER if dark else NIGHT}">Cassist</text>')
    return 760, 256, mark(dark) + word


def draw(drawing, scale, target, sources):
    width, height, body = drawing
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}">{body}\n</svg>\n'
    if sources:
        (sources / target.with_suffix(".svg").name).write_text(svg, encoding="utf-8")
    with tempfile.TemporaryDirectory() as folder:
        page, shot = Path(folder, "page.html"), Path(folder, "shot.png")
        page.write_text(f"<!doctype html><style>*{{margin:0}}svg{{display:block;width:{width}px}}</style>{svg}",
                        encoding="utf-8")
        subprocess.run([
            "/usr/bin/chromium", "--headless", "--no-sandbox", "--disable-gpu", "--hide-scrollbars",
            f"--user-data-dir={folder}/profile", "--default-background-color=00000000",
            f"--force-device-scale-factor={scale}", f"--window-size={width},{height}",
            f"--screenshot={shot}", page.as_uri(),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60)
        # Without dates or other notes. A logo loses its empty edges; an icon
        # keeps its narrow one, because its size is fixed.
        trim = [] if width == height else ["-trim", "+repage"]
        subprocess.run(["/usr/bin/magick", shot, *trim, "-strip", "-define", "png:compression-level=9",
                        "-define", "png:exclude-chunks=date,time", f"PNG32:{target}"], check=True)


def main():
    output = Path(sys.argv[1])
    sources = Path(sys.argv[2]) if len(sys.argv) > 2 else None
    for name, drawing in (("icon", icon), ("logo", logo)):
        for prefix, dark in (("", False), ("dark_", True)):
            draw(drawing(dark), 1, output / f"{prefix}{name}.png", sources)
            draw(drawing(dark), 2, output / f"{prefix}{name}@2x.png", None)


if __name__ == "__main__":
    main()
