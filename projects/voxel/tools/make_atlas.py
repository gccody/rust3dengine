#!/usr/bin/env python3
"""Generates the block texture atlas and hotbar icons of the voxel demo.

Every texture is procedural (seeded value noise and a few hand-placed
features), so the art is original and reproducible:

    python3 projects/voxel/tools/make_atlas.py

writes ``assets/textures/atlas.png`` (a 4x4 grid of 32 px cells, each a
16 px tile in the middle with its edge pixels repeated 8 px outwards so
mipmaps and filtering never bleed one tile into the next) and one 48 px
icon per placeable block under ``assets/textures/icons/``. Only the
standard library is used (PNG written with zlib).

The tile order must match ``TILE_*`` in ``scripts/blocks.spk``.
"""

import random
import struct
import zlib
from pathlib import Path

TILE = 16
CELL = 32
PAD = (CELL - TILE) // 2
GRID = 4

ROOT = Path(__file__).resolve().parent.parent


def write_png(path, width, height, rows):
    """Writes 8-bit RGBA rows (lists of (r, g, b, a) tuples) as a PNG."""
    raw = bytearray()
    for row in rows:
        raw.append(0)
        for r, g, b, a in row:
            raw += bytes((r, g, b, a))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(png)


def clamp(v):
    return max(0, min(255, int(round(v))))


def shade(color, k):
    return tuple(clamp(c * k) for c in color)


def mix(a, b, t):
    return tuple(clamp(x + (y - x) * t) for x, y in zip(a, b))


def noise_tile(seed, base, spread, speck=None, speck_rate=0.0):
    """A tile of per-pixel brightness noise around `base`."""
    rng = random.Random(seed)
    tile = []
    for _y in range(TILE):
        row = []
        for _x in range(TILE):
            c = shade(base, 1.0 + rng.uniform(-spread, spread))
            if speck is not None and rng.random() < speck_rate:
                c = shade(speck, 1.0 + rng.uniform(-0.08, 0.08))
            row.append(c)
        tile.append(row)
    return tile


# Palette: a cool, slightly teal world (the demo's own look).
MOSS = (96, 156, 92)
SOIL = (122, 88, 62)
ROCK = (128, 128, 136)
DUNE = (219, 200, 140)
BARK = (104, 76, 52)
RING = (176, 142, 96)
CANOPY = (58, 122, 84)
BOARD = (178, 136, 88)
CLAY = (164, 82, 66)
FROST = (236, 242, 250)


def moss_top():
    return noise_tile(1, MOSS, 0.12, speck=(130, 186, 104), speck_rate=0.12)


def soil():
    return noise_tile(3, SOIL, 0.14, speck=(92, 66, 48), speck_rate=0.15)


def moss_side():
    tile = soil()
    rng = random.Random(2)
    grass = noise_tile(1, MOSS, 0.12)
    for x in range(TILE):
        depth = 3 + rng.choice((0, 0, 1, 1, 2))
        for y in range(depth):
            tile[y][x] = grass[y][x]
    return tile


def rock():
    tile = noise_tile(4, ROCK, 0.1)
    rng = random.Random(40)
    # A few darker cracks.
    for _ in range(4):
        x, y = rng.randrange(TILE), rng.randrange(TILE)
        for _step in range(rng.randrange(3, 7)):
            tile[y][x] = shade(ROCK, 0.72)
            x = (x + rng.choice((-1, 0, 1))) % TILE
            y = (y + 1) % TILE
    return tile


def dune():
    return noise_tile(5, DUNE, 0.06, speck=(196, 176, 120), speck_rate=0.1)


def bark_side():
    tile = []
    rng = random.Random(6)
    stripes = [1.0 + rng.uniform(-0.18, 0.18) for _ in range(TILE)]
    for y in range(TILE):
        row = []
        for x in range(TILE):
            row.append(shade(BARK, stripes[x] * (1.0 + rng.uniform(-0.06, 0.06))))
        tile.append(row)
    return tile


def bark_top():
    tile = []
    rng = random.Random(7)
    for y in range(TILE):
        row = []
        for x in range(TILE):
            d = ((x - 7.5) ** 2 + (y - 7.5) ** 2) ** 0.5
            if d > 7.0:
                c = shade(BARK, 0.95)
            else:
                ring = 0.88 if int(d) % 3 == 0 else 1.0
                c = shade(RING, ring * (1.0 + rng.uniform(-0.04, 0.04)))
            row.append(c)
        tile.append(row)
    return tile


def canopy():
    tile = noise_tile(8, CANOPY, 0.22, speck=(40, 92, 64), speck_rate=0.2)
    rng = random.Random(80)
    for _ in range(10):
        x, y = rng.randrange(TILE), rng.randrange(TILE)
        tile[y][x] = shade((110, 170, 120), 1.0)
    return tile


def boards():
    tile = []
    rng = random.Random(9)
    for y in range(TILE):
        row = []
        plank = y // 4
        k = 1.0 + (plank % 2) * 0.06
        for x in range(TILE):
            c = shade(BOARD, k * (1.0 + rng.uniform(-0.05, 0.05)))
            if y % 4 == 3:
                c = shade(BOARD, 0.7)
            if x == (plank * 7 + 3) % TILE and y % 4 != 3:
                c = shade(BOARD, 0.75)
            row.append(c)
        tile.append(row)
    return tile


def bricks():
    tile = []
    rng = random.Random(10)
    mortar = (196, 188, 176)
    for y in range(TILE):
        row = []
        course = y // 4
        offset = 4 if course % 2 else 0
        for x in range(TILE):
            if y % 4 == 3 or (x + offset) % 8 == 7:
                c = shade(mortar, 1.0 + rng.uniform(-0.04, 0.04))
            else:
                c = shade(CLAY, 1.0 + rng.uniform(-0.1, 0.1))
            row.append(c)
        tile.append(row)
    return tile


def frost_top():
    return noise_tile(11, FROST, 0.03, speck=(214, 226, 240), speck_rate=0.1)


def frost_side():
    tile = rock()
    snow = frost_top()
    rng = random.Random(12)
    for x in range(TILE):
        for y in range(3 + rng.choice((0, 1, 1, 2))):
            tile[y][x] = snow[y][x]
    return tile


# Tile index -> generator (atlas cells left to right, top to bottom). The
# cells are grouped by colour in 2 x 2 quarters (greens, browns, greys and
# whites, sand), and the four cells no block uses repeat a tile of their
# quarter: the smallest mipmaps average a quarter, and the far land seen at
# a grazing angle samples them, so a quarter must not mix snow with grass
# (or with a placeholder colour).
TILES = [
    moss_top,    # 0
    canopy,      # 1
    soil,        # 2
    bark_side,   # 3
    moss_side,   # 4
    moss_top,    # 5 (repeat)
    bark_top,    # 6
    boards,      # 7
    rock,        # 8
    frost_side,  # 9
    dune,        # 10
    bricks,      # 11
    frost_top,   # 12
    frost_top,   # 13 (repeat)
    dune,        # 14 (repeat)
    dune,        # 15 (repeat)
]

# Hotbar icons: (file name, tile index).
ICONS = [
    ("moss", 4),
    ("soil", 2),
    ("rock", 8),
    ("dune", 10),
    ("bark", 3),
    ("canopy", 1),
    ("boards", 7),
    ("bricks", 11),
    ("frost", 12),
]


def main():
    size = CELL * GRID
    atlas = [[(0, 0, 0, 255)] * size for _ in range(size)]
    tiles = [make() for make in TILES]
    for index, tile in enumerate(tiles):
        cx, cy = (index % GRID) * CELL, (index // GRID) * CELL
        for y in range(CELL):
            for x in range(CELL):
                tx = min(TILE - 1, max(0, x - PAD))
                ty = min(TILE - 1, max(0, y - PAD))
                r, g, b = tile[ty][tx]
                atlas[cy + y][cx + x] = (r, g, b, 255)
    write_png(ROOT / "assets/textures/atlas.png", size, size, atlas)

    scale = 3
    for name, index in ICONS:
        tile = tiles[index]
        rows = []
        for y in range(TILE * scale):
            rows.append([(*tile[y // scale][x // scale], 255) for x in range(TILE * scale)])
        write_png(ROOT / f"assets/textures/icons/{name}.png", TILE * scale, TILE * scale, rows)


if __name__ == "__main__":
    main()
