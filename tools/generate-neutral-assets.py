#!/usr/bin/env python3
"""Generate the neutral, no-third-party-art defaults for the clean source tree."""
import argparse
import base64
import re
import math
import struct
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

def png(size, pixel, alpha):
    mode = 6 if alpha else 2
    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data +
                struct.pack(">I", zlib.crc32(kind + data)))
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        for x in range(size):
            rows.extend(pixel(x, y, size))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, mode, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))

def logo(x, y, n):
    x = (x + .5) / n - .5
    y = (y + .5) / n - .5
    r = math.hypot(x, y)
    if r > .48:
        return (0, 0, 0, 0)
    if .38 < r <= .43:
        return (95, 224, 211, 255)
    if -.21 < x < .21 and abs(y - .03) < .045:
        return (232, 246, 253, 255)
    if abs(y + .12) < .026 and abs(x) < .105:
        return (143, 167, 190, 255)
    return (16, 23, 36, 255)

def neutral(x, y, n):
    r = math.hypot(x - n*.5, y - n*.48) / (n*.7)
    v = max(0, min(9, round(9*(1-r))))
    return (9+v, 15+v, 25+v)

def ico(sizes):
    images = [(n, png(n, logo, True)) for n in sizes]
    offset = 6 + 16 * len(images)
    table = bytearray(struct.pack("<HHH", 0, 1, len(images)))
    for n, data in images:
        table.extend(struct.pack("<BBBBHHII", n if n<256 else 0, n if n<256 else 0, 0, 0, 1, 32, len(data), offset))
        offset += len(data)
    return bytes(table) + b"".join(data for _, data in images)

def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--check", action="store_true", help="verify the checked-in neutral defaults without writing")
    args = ap.parse_args()
    files = {
        "editor/icons/icon.ico": ico([16, 20, 24, 32, 40, 48, 64, 128, 256]),
        "editor/icons/tray.png": png(32, logo, True),
        "editor-ui/studio-mark.png": png(64, logo, True),
        "assets/background.png": png(480, neutral, False),
    }
    for rel, data in files.items():
        p = ROOT / rel
        if args.check:
            if p.read_bytes() != data:
                raise SystemExit(f"Generated neutral asset differs: {rel}")
        else:
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(data)

    index = ROOT / "editor-ui/index.html"
    html = index.read_bytes()
    embedded = b'src="data:image/png;base64,' + base64.b64encode(files["editor-ui/studio-mark.png"]) + b'"'
    pattern = rb'(<img class="brand-mark"[^>]*?)(src="data:image/png;base64,[A-Za-z0-9+/=]+")'
    updated, count = re.subn(pattern, lambda match: match[1] + embedded, html)
    if count != 1:
        raise SystemExit("Unable to identify one embedded studio mark")
    if args.check:
        if updated != html:
            raise SystemExit("Embedded studio mark differs from the generated default")
    else:
        index.write_bytes(updated)

if __name__ == "__main__":
    main()
