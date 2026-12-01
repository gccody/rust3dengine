#!/usr/bin/env python3
"""Generates the sandbox's UI textures (assets/ui/*.png) with the standard library only.

* panel.png  - 32x32 white rounded panel with a soft 2 px rim (9-slice border 10)
* frame.png  - 32x32 white rounded frame, transparent centre (9-slice border 10)
* check.png  - 32x32 white check mark on transparent

Run from the project directory: python3 tools/make_ui_images.py
"""

import math
import os
import struct
import zlib


def write_png(path, w, h, pixel):
    rows = []
    for y in range(h):
        row = bytearray([0])
        for x in range(w):
            r, g, b, a = pixel(x + 0.5, y + 0.5)
            row += bytes((r, g, b, a))
        rows.append(bytes(row))
    raw = b"".join(rows)

    def chunk(kind, data):
        c = struct.pack(">I", len(data)) + kind + data
        return c + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def rounded_distance(x, y, w, h, r):
    """Signed distance to a rounded rectangle (negative inside)."""
    qx = abs(x - w / 2) - (w / 2 - r)
    qy = abs(y - h / 2) - (h / 2 - r)
    outside = math.hypot(max(qx, 0.0), max(qy, 0.0))
    inside = min(max(qx, qy), 0.0)
    return outside + inside - r


def coverage(d):
    return max(0.0, min(1.0, 0.5 - d))


def panel(x, y):
    d = rounded_distance(x, y, 32, 32, 8)
    a = coverage(d)
    shade = 255 if d < -2 else 200
    return shade, shade, shade, int(a * 255)


def frame(x, y):
    d = rounded_distance(x, y, 32, 32, 8)
    a = coverage(d) * (1.0 - coverage(d + 3))
    return 255, 255, 255, int(a * 255)


def check(x, y):
    # Two thick strokes: (7,17)-(13,23) and (13,23)-(25,9).
    def seg(px, py, ax, ay, bx, by):
        vx, vy = bx - ax, by - ay
        t = max(0.0, min(1.0, ((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy)))
        return math.hypot(px - (ax + t * vx), py - (ay + t * vy))

    d = min(seg(x, y, 7, 17, 13, 23), seg(x, y, 13, 23, 25, 9)) - 2.5
    return 255, 255, 255, int(coverage(d) * 255)


def main():
    out = os.path.join("assets", "ui")
    os.makedirs(out, exist_ok=True)
    write_png(os.path.join(out, "panel.png"), 32, 32, panel)
    write_png(os.path.join(out, "frame.png"), 32, 32, frame)
    write_png(os.path.join(out, "check.png"), 32, 32, check)


if __name__ == "__main__":
    main()
