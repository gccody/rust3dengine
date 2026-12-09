#!/usr/bin/env python3
"""Converts the LTC fit of Heitz et al. into the table the renderer embeds.

Area lights shade their specular highlight with linearly transformed cosines
("Real-Time Polygonal-Light Shading with Linearly Transformed Cosines",
Eric Heitz, Jonathan Dupuy, Stephen Hill and David Neubelt, ACM TOG 35(4),
SIGGRAPH 2016). The fitted GGX tables are published with the paper's code,
https://github.com/selfshadow/ltc_code, as `fit/results/ltc.js` (BSD-2-Clause
style licence with a citation clause, copied to
`crates/ember-renderer/src/luts/LICENSE-ltc`); three.js ships the same numbers.

The output, `crates/ember-renderer/src/luts/ltc.bin`, is the two 64x64 RGBA
tables unchanged, as little-endian f32: `g_ltc_1` (the inverse matrix entries
m00, m02, m20, m22), then `g_ltc_2` (magnitude, Fresnel, unused, horizon-clipped
sphere form factor), each row-major with roughness along x and
sqrt(1 - cos theta) along y. The renderer normalizes and resamples them at
start-up (`ember_renderer::ltc`).

Usage: tools/make_ltc_table.py path/to/ltc_code/fit/results/ltc.js
"""

import pathlib
import re
import struct
import sys

SIZE = 64
OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/ember-renderer/src/luts/ltc.bin"


def table(source: str, name: str) -> list[float]:
    match = re.search(name + r"\s*=\s*\[([^\]]*)\]", source)
    if match is None:
        sys.exit(f"{name} not found")
    values = [float(v) for v in match.group(1).split(",") if v.strip()]
    if len(values) != SIZE * SIZE * 4:
        sys.exit(f"{name}: {len(values)} values, expected {SIZE * SIZE * 4}")
    return values


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    source = pathlib.Path(sys.argv[1]).read_text()
    values = table(source, "g_ltc_1") + table(source, "g_ltc_2")
    OUT.write_bytes(struct.pack(f"<{len(values)}f", *values))
    print(f"wrote {OUT} ({len(values)} floats)")


if __name__ == "__main__":
    main()
