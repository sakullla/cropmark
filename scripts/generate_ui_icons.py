#!/usr/bin/env python3
"""Build the Cropmark SVG family and Rust asset index, entirely offline.

Run python scripts/generate_ui_icons.py after editing the masters below.
Use --check to verify committed output without writing any files.
"""
import argparse
from pathlib import Path
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[1] / "src-tauri"
ASSETS = ROOT / "assets/icons"


def box(x, y, w, h, r=2):
    return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}"/>'


def dot(x, y, r=1.2):
    return f'<circle cx="{x}" cy="{y}" r="{r}" fill="currentColor" stroke="none"/>'


def ring(x=12, y=12, r=9):
    return f'<circle cx="{x}" cy="{y}" r="{r}"/>'


def path(d):
    return f'<path d="{d}"/>'


# 24 unit optical grid. Most marks occupy 18–19 units. Rounded end caps
# and solid optical dots keep the smallest controls legible at 16 px.
SEARCH = ring(10.4, 10.4, 6.9) + path("M15.6 15.6 21 21")
CORNERS = path("M3 9V5.5Q3 3 5.5 3H9M15 3H18.5Q21 3 21 5.5V9M21 15V18.5Q21 21 18.5 21H15M9 21H5.5Q3 21 3 18.5V15")
EDIT = path("M4 15.5 15.8 3.7a2.9 2.9 0 0 1 4.1 4.1L8 19.6 3 21ZM14 5.6l4.2 4.2")
GLYPHS = {
    "capture": CORNERS + path("M8.5 12h7M12 8.5v7"),
    "window": box(2.5, 4, 19, 16, 3) + path("M3 9H21") + dot(6, 6.5, .8),
    "full": box(2, 4, 20, 13.5, 2.5) + path("M8 21h8M12 18v3"),
    "screen": box(2, 3, 15, 12) + path("M20 8q2 0 2 2v9q0 2-2 2H9q-2 0-2-2v-1"),
    "long": path("M8 18H6q-2 0-2-2V5q0-2 2-2h12q2 0 2 2v11q0 2-2 2h-2M8 7h8M8 11h5M12 15v7m-3-3 3 3 3-3"),
    "video": box(2, 5, 14, 14, 3) + dot(9, 12, 2.2) + path("M16 10 21 7Q22 6.5 22 8V16Q22 17.5 21 17L16 14"),
    "timer": ring(12, 13.5, 8) + path("M10 2h4M18 7l2-2M12 9v4.5l3 2"),
    "cursor": path("M4 3 21 12 13 13 10 21Z"),
    "eyedropper": path("M10 6l8 8M12 8l4-4a3 3 0 0 1 4 4l-4 4M11 8 4 15l-1 6 6-1 7-7M6 14h6"),
    "arrow": path("M4.5 19.5 19 5M7.5 5H19V16.5"),
    "line": path("M4 20 20 4"),
    "rect": box(3.2, 4.5, 17.6, 15, 3),
    "ellipse": '<ellipse cx="12" cy="12" rx="9.5" ry="7.8"/>',
    "text": path("M4 8V5Q4 4 5 4H19Q20 4 20 5V8M12 4V20M8 20H16"),
    "highlighter": path("M5 13 15 3q1-1 2 0l4 4q1 1 0 2L11 19ZM6 14l-3 5 1 1 6-2M14 21h7"),
    "pen": path("M3 21 6 9l8-3 4 4-3 8ZM14 6l3-3 4 4-3 3M4 20l5.5-5.5") + ring(11, 13, 1.6),
    "mosaic": "".join(box(x, y, 4, 4, .7) for x in (3, 10, 17) for y in (3, 10, 17) if (x + y) % 2 == 0)
              + "".join(dot(x, y, 1.5) for x, y in [(12, 5), (5, 12), (19, 12), (12, 19)]),
    "blur": path("M12 2C10 5 4.7 10 4.7 14A7.3 7.3 0 0 0 19.3 14C19.3 10 14 5 12 2ZM8.5 14Q9 17 12 17.5"),
    "number": ring() + path("M9.5 10 12.5 7.5V16.5M10 16.5H15"),
    "spotlight": ring(12, 12, 7) + path("M12 2v5M12 17v5M2 12h5M17 12h5"),
    "search": SEARCH,
    "magnifier": SEARCH + path("M7.5 10.5h6M10.5 7.5v6"),
    "bubble": path("M7 4H17Q21 4 21 8V13Q21 17 17 17H12L6 21V17Q3 17 3 13V8Q3 4 7 4Z") + "".join(dot(x, 10.5, .95) for x in (8, 12, 16)),
    "sticker": path("M8 3H16Q21 3 21 8V14L14 21H8Q3 21 3 16V8Q3 3 8 3ZM14 20V17Q14 14 17 14H20M7.5 12Q9 15 12 14") + dot(8, 8.5) + dot(14, 8.5),
    "erase": path("M3 13 13 3Q14 2 15 3L21 9Q22 10 21 11L11 21H9L3 15Q2 14 3 13ZM7 9l8 8M11 21h10"),
    "ocr": CORNERS + path("M8 10V8H16V10M12 8V16M10 16h4"),
    "qr": box(3, 3, 6.5, 6.5, 1) + box(14.5, 3, 6.5, 6.5, 1) + box(3, 14.5, 6.5, 6.5, 1) + path("M14.5 14.5H17V17H21V21M14.5 20V21M21 14V14.1"),
    "edit": EDIT + path("M13 20h8"),
    "undo": path("M9 4 3 10l6 6M4 10h11a5 5 0 0 1 0 10h-3"),
    "redo": path("M15 4l6 6-6 6M20 10H9a5 5 0 0 0 0 10h3"),
    "trash": path("M3 6H21M5.5 6l1 13q0 2 2 2h7q2 0 2-2l1-13M9 6V4q0-1 1-1h4q1 0 1 1v2M10 10v7M14 10v7"),
    "copy": box(8, 8, 13, 13, 3) + path("M15.5 5Q15 3 12.5 3H6Q3 3 3 6V13Q3 15 5 15.5"),
    "grid": "".join(box(x, y, 7, 7, 1.5) for x in (3, 14) for y in (3, 14)),
    "list": path("M8 5h13M8 12h13M8 19h13") + "".join(dot(3.5, y, 1.5) for y in (5, 12, 19)),
    "quick-save": path("M14 2 6.5 11H12L10 17 18 8H12.5ZM3 15V18Q3 21 6 21H18Q21 21 21 18V15"),
    "save": path("M12 3V15M7 10l5 5 5-5M3 15V18Q3 21 6 21H18Q21 21 21 18V15"),
    "export": path("M12 15V2M7 7l5-5 5 5M6 10H5Q3 10 3 12V19Q3 21 5 21H19Q21 21 21 19V12Q21 10 19 10H18"),
    "pin": path("M14 3 21 10 17.5 11 14 15V19L5 10H9L13 6.5ZM9.5 14.5 3 21"),
    "crop": path("M6 2V16Q6 18 8 18H22M2 6H16Q18 6 18 8V22"),
    "magic": path("M10 4C11 10 12 11 18 12 12 13 11 14 10 20 9 14 8 13 2 12 8 11 9 10 10 4ZM19 2V8M16 5H22M19 16V20M17 18H21"),
    "left": path("M3 4v6h6M3 10a9 9 0 1 1 2 8"),
    "right": path("M21 4v6h-6M21 10a9 9 0 1 0-2 8"),
    "flip-x": path("M12 2v20M8 5 2 19h6ZM16 5l6 14h-6Z"),
    "flip-y": path("M2 12h20M5 8l14-6v6ZM5 16l14 6v-6Z"),
    "history": path("M3 4v6h6M3 10a9 9 0 1 1 2 8M12 7v5l3.5 2"),
    "keyboard": box(2, 5, 20, 14, 3) + "".join(dot(x, y, .94) for x in (6, 10, 14, 18) for y in (9, 12)) + path("M8 15.5H16"),
    "general": path("M3 6h8M16 6h5M3 12h4M12 12h9M3 18h10M18 18h3") + "".join(ring(x, y, 2.3) for x, y in [(13.5, 6), (9.5, 12), (15.5, 18)]),
    "settings": ring(12, 12, 3.3) + path("M10 2H14L15 5 17 6 20 5 22 9 20 11V13L22 15 20 19 17 18 15 19 14 22H10L9 19 7 18 4 19 2 15 4 13V11L2 9 4 5 7 6 9 5Z"),
    "guide": path("M12 6Q7 3 2 5V19Q7 17 12 20 17 17 22 19V5Q17 3 12 6V20"),
    "folder": path("M2 7Q2 4 5 4H9L12 7H19Q22 7 22 10V17Q22 20 19 20H5Q2 20 2 17ZM2 10H22"),
    "about": ring() + dot(12, 8) + path("M11 11.5h1.5v5"),
    "help": ring() + dot(12, 16.7) + path("M9.5 9a2.6 2.6 0 1 1 4 2.3Q12 12 12 13.5"),
    "alert": ring() + path("M12 7v6") + dot(12, 16.5),
    "star": path("M12 2.5 15 9 22 9.7 17 14.5 18.2 21 12 17.7 5.8 21 7 14.5 2 9.7 9 9Z"),
    "more": "".join(dot(x, 12, 1.7) for x in (5, 12, 19)),
    "check": path("M4 12 9.5 17.5 20 6.5"),
    "close": path("M5.5 5.5 18.5 18.5M18.5 5.5 5.5 18.5"),
    "plus": path("M4 12h16M12 4v16"),
    "minus": path("M4 12h16"),
    "up": path("M5.5 15 12 8.5 18.5 15"),
    "down": path("M5.5 9 12 15.5 18.5 9"),
    "play": path("M6 5Q6 3 8 4L20 11Q21.5 12 20 13L8 20Q6 21 6 19Z"),
    "pause": box(5, 4, 4, 16, 1.5) + box(15, 4, 4, 16, 1.5),
    "group": box(2, 2, 8, 8) + box(14, 2, 8, 8) + box(2, 14, 8, 8) + box(14, 14, 8, 8),
}

TILES = {
    "capture": ("63B9FF", "1976F4"), "keyboard": ("BA99FC", "8656E3"),
    "video": ("FF867B", "F34458"), "history": ("FFCA62", "F68A20"),
    "export": ("6DDCAF", "1FAB7A"), "general": ("A7ACB8", "697282"),
    "about": ("6DD3EF", "2996CB"),
}


def brand():
    return """<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="base" x2="0" y2="1">
      <stop stop-color="#197D78"/>
      <stop offset=".32" stop-color="#095954"/>
      <stop offset="1" stop-color="#003F40"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="44" height="44" rx="10" fill="url(#base)"/>
  <path d="M11.5 18.5v-7h7M29.5 11.5h7v7M36.5 29.5v7h-7M18.5 36.5h-7v-7"
        fill="none" stroke="#71F5DF" stroke-width="3" stroke-linejoin="round" stroke-linecap="round"/>
  <rect x="17" y="19" width="14" height="10" rx="1.5" fill="#71F5DF"/>
</svg>
"""


def svg(name, tile=False):
    color = "white" if tile else "currentColor"
    weight = 2 if tile else 1.85
    body = GLYPHS[name].replace("currentColor", color)
    mark = (f'<g fill="none" stroke="{color}" stroke-width="{weight}" '
            f'stroke-linecap="round" stroke-linejoin="round">{body}</g>')
    if tile:
        top, bottom = TILES[name]
        mark = (f'<defs><linearGradient id="t" x2="0" y2="1"><stop stop-color="#{top}"/>'
                f'<stop offset="1" stop-color="#{bottom}"/></linearGradient></defs>'
                '<rect width="24" height="24" rx="6" fill="url(#t)"/>'
                f'<g transform="translate(3 3) scale(.75)">{mark}</g>')
    return ('<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" '
            f'viewBox="0 0 24 24">\n  {mark}\n</svg>\n')


def outputs():
    yield ASSETS / "brand.svg", brand()
    index = ["// Generated by scripts/generate_ui_icons.py", "icon_set! {"]
    for name in sorted(GLYPHS):
        yield ASSETS / f"{name}.svg", svg(name)
        variant = name.title().replace("-", "")
        index.append(f'    {variant} => "{name}",')
    index.extend(["}", "", "icon_tiles! {"])
    for name in sorted(TILES):
        yield ASSETS / f"tile-{name}.svg", svg(name, True)
        index.append(f'    "tile-{name}",')
    index.append("}")
    yield ROOT / "crates/cropmark-imaging/src/icons/generated.rs", "\n".join(index) + "\n"


def sheet():
    names = list(GLYPHS)
    rows = (len(names) + 8) // 9
    height = 166 + rows * 80
    parts = [f'<svg xmlns="http://www.w3.org/2000/svg" width="1100" height="{height}" '
             f'viewBox="0 0 1100 {height}" font-family="Segoe UI, sans-serif">',
             '<rect width="100%" height="100%" fill="#f4f6fa"/>',
             '<text x="100" y="66" font-weight="600" font-size="27" fill="#242937">Cropmark</text>',
             f'<rect x="30" y="112" width="1040" height="{height - 142}" rx="22" fill="white"/>']

    def place(source, x, y, scale=1):
        body = source.split(">", 1)[1].split("</svg>")[0]
        body = body.replace("currentColor", "#252b38")
        body = body.replace('id="t"', f'id="t{x}"').replace("#t)", f"#t{x})")
        parts.append(f'<g transform="translate({x} {y}) scale({scale})">{body}</g>')

    place(brand(), 38, 32)
    for i, name in enumerate(TILES):
        place(svg(name, True), 690 + 54 * i, 38, 1.5)
    for i, name in enumerate(names):
        x, y = 94 + (i % 9) * 114, 140 + (i // 9) * 80
        place(svg(name), x - 12, y)
        parts.append(f'<text x="{x}" y="{y + 46}" font-size="13" '
                     f'text-anchor="middle" fill="#676f80">{name}</text>')
    return "\n".join(parts + ["</svg>", ""])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--sheet", type=Path, help="also export an SVG contact sheet")
    args = parser.parse_args()
    stale = []
    for target, text in outputs():
        if target.suffix == ".svg":
            ElementTree.fromstring(text)
        if target.exists() and target.read_text(encoding="utf-8") == text:
            continue
        if args.check:
            stale.append(str(target))
        else:
            target.parent.mkdir(exist_ok=True, parents=True)
            target.write_text(text, encoding="utf-8", newline="\n")
    if stale:
        raise SystemExit("Outdated icons\n" + "\n".join(stale))
    if args.sheet:
        args.sheet.parent.mkdir(exist_ok=True, parents=True)
        args.sheet.write_text(sheet(), encoding="utf-8", newline="\n")
    print(f"{len(GLYPHS)} symbols, {len(TILES)} tiles, 1 brand mark")


if __name__ == "__main__":
    main()
