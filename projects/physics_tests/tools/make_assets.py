#!/usr/bin/env python3
"""Generates the meshes of the Physics Tests port from the upstream Godot demo.

    python3 projects/physics_tests/tools/make_assets.py <godot-demo-projects>/3d/physics_tests

Writes, into projects/physics_tests/assets/models/:

* ground.glb       the static plane of tests/static_scene_plane.tscn (two
                   triangles, 100 m x 100 m), used for both drawing and the
                   triangle-mesh collider, like Godot's ConcavePolygonShape3D;
* robot_head.glb   the robot head collision of tests/static_scene.tscn
                   (assets/robot_head/godot3_robot_head_collision.tres, CC-BY
                   James Redmond) with the scene's transform baked in;
* convex.glb       the four-point ConvexPolygonShape3D of the performance tests.

Godot lists triangles clockwise; glTF wants them counter-clockwise, so every
triangle is flipped. Normals are flat (one per triangle).
"""

import json
import math
import os
import re
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(os.path.dirname(HERE), "assets", "models")


def packed_vec3(text):
    m = re.search(r"PackedVector3Array\(([^)]*)\)", text)
    nums = [float(x) for x in m.group(1).split(",")]
    return [tuple(nums[i : i + 3]) for i in range(0, len(nums), 3)]


def sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def normalize(v):
    n = math.sqrt(sum(c * c for c in v)) or 1.0
    return tuple(c / n for c in v)


def transform(rows, origin, p):
    return tuple(sum(rows[i][k] * p[k] for k in range(3)) + origin[i] for i in range(3))


def flat_triangles(godot_points):
    """Godot (clockwise) triangle soup -> glTF positions and flat normals."""
    positions, normals = [], []
    for i in range(0, len(godot_points) - 2, 3):
        a, b, c = godot_points[i : i + 3]
        tri = (a, c, b)
        n = normalize(cross(sub(tri[1], tri[0]), sub(tri[2], tri[0])))
        positions.extend(tri)
        normals.extend([n, n, n])
    return positions, normals


def write_glb(path, name, positions, normals, color):
    blob = struct.pack(f"<{len(positions) * 3}f", *[c for p in positions for c in p])
    nblob = struct.pack(f"<{len(normals) * 3}f", *[c for p in normals for c in p])
    mins = [min(p[i] for p in positions) for i in range(3)]
    maxs = [max(p[i] for p in positions) for i in range(3)]
    gltf = {
        "asset": {"version": "2.0", "generator": "physics_tests/tools/make_assets.py"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": name, "mesh": 0}],
        "materials": [
            {"pbrMetallicRoughness": {"baseColorFactor": color, "metallicFactor": 0.0, "roughnessFactor": 0.8}}
        ],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}, "material": 0}]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": len(positions), "type": "VEC3", "min": mins, "max": maxs},
            {"bufferView": 1, "componentType": 5126, "count": len(normals), "type": "VEC3"},
        ],
        "bufferViews": [
            {"buffer": 0, "byteLength": len(blob)},
            {"buffer": 0, "byteOffset": len(blob), "byteLength": len(nblob)},
        ],
        "buffers": [{"byteLength": len(blob) + len(nblob)}],
    }
    data = blob + nblob
    js = json.dumps(gltf, separators=(",", ":")).encode()
    js += b" " * (-len(js) % 4)
    data += b"\0" * (-len(data) % 4)
    total = 12 + 8 + len(js) + 8 + len(data)
    out = struct.pack("<III", 0x46546C67, 2, total)
    out += struct.pack("<II", len(js), 0x4E4F534A) + js
    out += struct.pack("<II", len(data), 0x004E4942) + data
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(out)
    print(f"wrote {os.path.relpath(path)} ({len(positions) // 3} triangles)")


def main():
    if len(sys.argv) != 2:
        print(__doc__)
        sys.exit(2)
    src = sys.argv[1]

    # Static plane: CollisionShape transform scales the 2x2 quad by 50 on X and Z.
    plane = packed_vec3(open(os.path.join(src, "tests/static_scene_plane.tscn")).read())
    plane = [transform([[50, 0, 0], [0, 1, 0], [0, 0, 50]], (0, 0, 0), p) for p in plane]
    pos, nrm = flat_triangles(plane)
    write_glb(os.path.join(OUT, "ground.glb"), "ground", pos, nrm, [0.42, 0.45, 0.5, 1.0])

    # Robot head: StaticBodyHead's transform from tests/static_scene.tscn.
    scene = open(os.path.join(src, "tests/static_scene.tscn")).read()
    m = re.search(r'name="StaticBodyHead".*?\ntransform = Transform3D\(([^)]*)\)', scene, re.S)
    a = [float(x) for x in m.group(1).split(",")]
    rows, origin = [a[0:3], a[3:6], a[6:9]], a[9:12]
    head = packed_vec3(open(os.path.join(src, "assets/robot_head/godot3_robot_head_collision.tres")).read())
    head = [transform(rows, origin, p) for p in head]
    pos, nrm = flat_triangles(head)
    write_glb(os.path.join(OUT, "robot_head.glb"), "robot_head", pos, nrm, [0.55, 0.6, 0.68, 1.0])

    # Convex: the hull of the four points of the performance tests' ConvexPolygonShape3D.
    contacts = open(os.path.join(src, "tests/performance/test_perf_contacts.tscn")).read()
    pts = packed_vec3(contacts)
    centre = tuple(sum(p[i] for p in pts) / 4 for i in range(3))
    tris = []
    for skip in range(4):
        a, b, c = [p for i, p in enumerate(pts) if i != skip]
        n = cross(sub(b, a), sub(c, a))
        # Counter-clockwise seen from outside.
        if sum(n[i] * (a[i] - centre[i]) for i in range(3)) < 0:
            b, c = c, b
        tris.extend([a, c, b])  # flat_triangles flips Godot's order back
    pos, nrm = flat_triangles(tris)
    write_glb(os.path.join(OUT, "convex.glb"), "convex", pos, nrm, [1.0, 1.0, 1.0, 1.0])


if __name__ == "__main__":
    main()
