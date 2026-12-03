#!/usr/bin/env python3
"""Generates the Cinderfall Arena level and prefabs from primitives.

    python3 projects/arena/tools/build_arena.py

Writes scenes/arena.scene.ron and prefabs/*.prefab.ron. The level is laid
out in code so its geometry stays consistent (ramps meet balconies, floor
slabs frame the lava pit exactly, visuals match colliders). Edit this file
and re-run it rather than hand-editing the generated RON.

Coordinates: metres, +Y up, -Z is "north". The arena floor is the square
|x|, |z| <= 30 with its top at y = 0; the lava pit is |x|, |z| < 6.
"""

import math
import os

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")

# ----------------------------------------------------------------- helpers


def f(v):
    s = f"{v:.6f}".rstrip("0")
    return s + "0" if s.endswith(".") else s


def vec(v):
    return "(" + ", ".join(f(x) for x in v) + ")"


def quat_axis(axis, deg):
    a = math.radians(deg) / 2
    s = math.sin(a)
    x, y, z = axis
    n = math.sqrt(x * x + y * y + z * z)
    return (x / n * s, y / n * s, z / n * s, math.cos(a))


def quat_mul(a, b):
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return (
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    )


def quat_rotate(q, v):
    x, y, z, w = q
    vx, vy, vz = v
    # v' = q v q*
    tx = 2 * (y * vz - z * vy)
    ty = 2 * (z * vx - x * vz)
    tz = 2 * (x * vy - y * vx)
    return (
        vx + w * tx + (y * tz - z * ty),
        vy + w * ty + (z * tx - x * tz),
        vz + w * tz + (x * ty - y * tx),
    )


IDENT = (0.0, 0.0, 0.0, 1.0)


def material(color, rough=0.8, metal=0.0, emissive=(0, 0, 0), alpha=1.0):
    c = tuple(color) + (alpha,)
    return (
        f"(base_color: {vec(c)}, metallic: {f(metal)}, roughness: {f(rough)}, "
        f"emissive: {vec(emissive)}, emissive_strength: 1.0)"
    )


class Doc:
    def __init__(self):
        self.entities = []
        self.next_id = 1

    def add(self, name, pos=(0, 0, 0), rot=IDENT, scale=(1, 1, 1), parent=None, tags=None, **parts):
        eid = self.next_id
        self.next_id += 1
        lines = [f"      id: {eid},", f'      name: "{name}",']
        if parent is not None:
            lines.append(f"      parent: {parent},")
        if tags:
            lines.append("      tags: [" + ", ".join(f'"{t}"' for t in tags) + "],")
        lines.append(
            f"      transform: (translation: {vec(pos)}, rotation: {vec(rot)}, scale: {vec(scale)}),"
        )
        for key in (
            "camera",
            "mesh_renderer",
            "directional_light",
            "point_light",
            "rigid_body",
            "velocity",
            "collider",
            "script",
            "audio_source",
            "audio_listener",
        ):
            if key in parts and parts[key] is not None:
                lines.append(f"      {key}: {parts[key]},")
        self.entities.append("    (\n" + "\n".join(lines) + "\n    ),")
        return eid

    def render_entities(self):
        return "\n".join(self.entities)


def mesh(prim, mat, shadows=True):
    s = f"(mesh: Primitive({prim}), material: {mat}"
    if not shadows:
        s += ", cast_shadows: false"
    return s + ")"


def box_collider(half=(0.5, 0.5, 0.5), friction=0.6, sensor=False, offset=None, extra=""):
    s = f"(shape: Box(half_extents: {vec(half)}), friction: {f(friction)}"
    if offset:
        s += f", offset: {vec(offset)}"
    if sensor:
        s += ", is_sensor: true"
    return s + extra + ")"


FIXED = "(body_type: Fixed)"


def script(path, fields=None):
    if not fields:
        return f'(path: "{path}")'
    parts = []
    for k, v in fields.items():
        if isinstance(v, bool):
            parts.append(f'"{k}": Bool({str(v).lower()})')
        elif isinstance(v, int):
            parts.append(f'"{k}": Int({v})')
        elif isinstance(v, float):
            parts.append(f'"{k}": Float({f(v)})')
        elif isinstance(v, str):
            parts.append(f'"{k}": Str("{v}")')
        elif isinstance(v, tuple) and len(v) == 3:
            parts.append(f'"{k}": Vec3({vec(v)})')
        else:
            raise ValueError(k)
    return f'(path: "{path}", fields: {{' + ", ".join(parts) + "})"


# ----------------------------------------------------------------- palette

BASALT_A = (0.055, 0.05, 0.048)
BASALT_B = (0.075, 0.066, 0.06)
STONE = (0.13, 0.11, 0.1)
STONE_DARK = (0.07, 0.06, 0.055)
METAL = (0.32, 0.29, 0.27)
EMBER = (5.0, 1.4, 0.25)
EMBER_SOFT = (2.2, 0.55, 0.1)
LAVA_EMISSIVE = (1.25, 0.2, 0.015)
CYAN = (0.3, 2.6, 3.2)
CYAN_DIM = (0.08, 0.6, 0.8)
FRICTION = 0.7


def solid(doc, name, center, size, color=STONE, rough=0.85, metal=0.0, emissive=(0, 0, 0), rot=IDENT,
          tags=None, shadows=True, friction=FRICTION, prim="Cube"):
    """A static box: mesh and matching collider (collider scales with the entity)."""
    collider = box_collider(friction=friction)
    if prim == "Cylinder":
        collider = f"(shape: Cylinder(half_height: 0.5, radius: 0.5), friction: {f(friction)})"
    return doc.add(
        name,
        center,
        rot,
        size,
        tags=tags,
        mesh_renderer=mesh(prim, material(color, rough, metal, emissive), shadows),
        rigid_body=FIXED,
        collider=collider,
    )


def visual(doc, name, center, size, color, rough=0.8, metal=0.0, emissive=(0, 0, 0), rot=IDENT,
           prim="Cube", shadows=True, parent=None, tags=None):
    return doc.add(
        name,
        center,
        rot,
        size,
        parent=parent,
        tags=tags,
        mesh_renderer=mesh(prim, material(color, rough, metal, emissive), shadows),
    )


def collider_only(doc, name, center, size, tags=None, friction=FRICTION):
    return doc.add(name, center, IDENT, size, tags=tags, rigid_body=FIXED, collider=box_collider(friction=friction))


def light(doc, name, pos, color, intensity, rng, parent=None):
    return doc.add(
        name, pos, parent=parent, point_light=f"(color: {vec(color)}, intensity: {f(intensity)}, range: {f(rng)})"
    )


# ----------------------------------------------------------------- level


def build_scene():
    d = Doc()

    # --- Game logic, player, camera -------------------------------------
    d.add("Game", (0, 12, 0), script=script("scripts/game.spk"),
          audio_source='(path: "assets/audio/ambient.wav", volume: 0.35, looping: true, spatial: false, play_on_start: true)')
    player = d.add(
        "Player",
        (0, 1.0, 16.0),
        tags=["player"],
        rigid_body="(body_type: Dynamic, lock_rotations: true, can_sleep: false, ccd: true)",
        collider=f"(shape: Capsule(half_height: 0.5, radius: 0.4), friction: 0.0, friction_combine: Min, density: 60.0)",
        script=script("scripts/player.spk"),
    )
    head = d.add(
        "Head",
        (0, 0.62, 0),
        parent=player,
        camera="(fov_y_degrees: 78.0, near: 0.03, far: 250.0, primary: true)",
        audio_listener="(volume: 1.0)",
    )
    # Weapon view models (children of the camera; the player script picks one).
    gun = d.add("Gun", (0.2, -0.19, -0.5), scale=(0.75, 0.75, 0.75), parent=head)
    # Rifle: slim body, long barrel, glowing cell.
    rifle = d.add("Rifle Model", (0, 0, 0), parent=gun)
    visual(d, "Rifle Body", (0, 0, 0.02), (0.07, 0.09, 0.32), METAL, 0.35, 0.9, parent=rifle, shadows=False)
    visual(d, "Rifle Barrel", (0, 0.01, -0.22), (0.035, 0.035, 0.22), (0.1, 0.1, 0.11), 0.3, 1.0, parent=rifle, shadows=False)
    visual(d, "Rifle Cell", (0.0, 0.05, 0.0), (0.03, 0.015, 0.1), (0.1, 0.3, 0.4), 0.4, 0.0, CYAN_DIM, parent=rifle, shadows=False)
    visual(d, "Rifle Grip", (0, -0.08, 0.1), (0.05, 0.1, 0.05), STONE_DARK, 0.7, parent=rifle, shadows=False)
    # Scattergun: wide double barrel.
    shotgun = d.add("Scatter Model", (0, 0, 0), parent=gun)
    visual(d, "Scatter Body", (0, 0, 0.04), (0.11, 0.1, 0.3), (0.2, 0.12, 0.08), 0.6, 0.2, parent=shotgun, shadows=False)
    visual(d, "Scatter Barrel L", (-0.026, 0.02, -0.17), (0.045, 0.045, 0.24), METAL, 0.3, 1.0, parent=shotgun, shadows=False)
    visual(d, "Scatter Barrel R", (0.026, 0.02, -0.17), (0.045, 0.045, 0.24), METAL, 0.3, 1.0, parent=shotgun, shadows=False)
    visual(d, "Scatter Glow", (0, -0.03, -0.05), (0.1, 0.015, 0.08), (0.2, 0.05, 0.0), 0.5, 0.0, EMBER_SOFT, parent=shotgun, shadows=False)
    # Cinder launcher: chunky tube with an ember core.
    launcher = d.add("Launcher Model", (0, 0, 0), parent=gun)
    visual(d, "Launcher Tube", (0, 0.01, -0.06), (0.12, 0.12, 0.46), (0.16, 0.15, 0.15), 0.4, 0.8, parent=launcher, shadows=False)
    visual(d, "Launcher Core", (0, 0.075, 0.02), (0.06, 0.03, 0.2), (0.4, 0.1, 0.0), 0.4, 0.0, EMBER_SOFT, parent=launcher, shadows=False)
    visual(d, "Launcher Grip", (0, -0.1, 0.08), (0.05, 0.1, 0.06), STONE_DARK, 0.7, parent=launcher, shadows=False)
    visual(d, "Launcher Muzzle", (0, 0.01, -0.3), (0.14, 0.14, 0.04), (0.1, 0.1, 0.1), 0.3, 1.0, parent=launcher, shadows=False)
    flash = visual(d, "Muzzle Flash", (0, 0.01, -0.36), (0.05, 0.05, 0.05), (1, 0.6, 0.3), 0.5, 0.0, (9, 4, 1), prim="Sphere",
                   parent=gun, shadows=False)
    light(d, "Muzzle Light", (0, 0.05, -0.45), (1.0, 0.7, 0.4), 0.0, 7.0, parent=gun)

    # --- Lighting ----------------------------------------------------------
    sun_rot = quat_mul(quat_axis((0, 1, 0), -62), quat_axis((1, 0, 0), -38))
    d.add("Sun", (0, 30, 0), sun_rot,
          directional_light="(color: (1.0, 0.6, 0.42), intensity: 2.4, cast_shadows: true)")

    # --- Floor --------------------------------------------------------------
    # Collision: four slabs framing the pit (top at y = 0).
    collider_only(d, "Floor North", (0, -0.5, -18), (60, 1, 24), tags=["ground"])
    collider_only(d, "Floor South", (0, -0.5, 18), (60, 1, 24), tags=["ground"])
    collider_only(d, "Floor West", (-18, -0.5, 0), (24, 1, 12), tags=["ground"])
    collider_only(d, "Floor East", (18, -0.5, 0), (24, 1, 12), tags=["ground"])
    # Dark grout under the tiles (the collision slabs above have no mesh).
    for c, sz in (((0, -0.53, -18), (60, 1, 24)), ((0, -0.53, 18), (60, 1, 24)),
                  ((-18, -0.53, 0), (24, 1, 12)), ((18, -0.53, 0), (24, 1, 12))):
        visual(d, "Grout", c, sz, (0.02, 0.015, 0.012), 0.95, shadows=False)
    # Visual tiles (6 m), alternating shades; the pit (|x|,|z| < 6) is left open.
    for i in range(10):
        for j in range(10):
            x = -27 + 6 * i
            z = -27 + 6 * j
            if abs(x) < 6 and abs(z) < 6:
                continue
            shade = BASALT_A if (i + j) % 2 == 0 else BASALT_B
            visual(d, f"Tile {i}-{j}", (x, -0.25, z), (5.97, 0.5, 5.97), shade, 0.78 if (i + j) % 2 else 0.9, 0.05)
    # Glowing seams radiating from the pit.
    for sx, sz, w, dd in ((-3, -18, 0.06, 24), (3, 18, 0.06, 24), (-18, 3, 24, 0.06), (18, -3, 24, 0.06)):
        visual(d, "Ember Seam", (sx, 0.005, sz), (w, 0.02, dd), (0.2, 0.05, 0.0), 0.9, 0.0, (0.9, 0.22, 0.04), shadows=False)

    # --- Lava pit -------------------------------------------------------------
    solid(d, "Pit Floor", (0, -1.5, 0), (12, 1, 12), (0.1, 0.03, 0.01), 0.9, tags=["lava_floor"])
    visual(d, "Lava", (0, -0.85, 0), (12, 0.1, 12), (0.5, 0.1, 0.02), 0.6, 0.0, LAVA_EMISSIVE, shadows=False, tags=["lava_visual"])
    # Cooling crust plates drifting on the lava (dark, faintly glowing).
    import random
    rng = random.Random(7)
    for k in range(26):
        x = rng.uniform(-5.4, 5.4)
        z = rng.uniform(-5.4, 5.4)
        if abs(z) < 1.6:
            continue
        sx, sz = rng.uniform(0.5, 1.6), rng.uniform(0.4, 1.3)
        rot = quat_axis((0, 1, 0), rng.uniform(0, 180))
        visual(d, "Lava Crust", (x, -0.79, z), (sx, 0.05, sz), (0.015, 0.008, 0.006), 0.95, 0.0, (0.08, 0.008, 0.0),
               rot=rot, shadows=False, tags=["lava_crust"])
    # Pit rim: metal lip around the hole.
    for cx, cz, sx, sz in ((0, -6.15, 12.6, 0.3), (0, 6.15, 12.6, 0.3), (-6.15, 0, 0.3, 12.0), (6.15, 0, 0.3, 12.0)):
        visual(d, "Pit Rim", (cx, 0.02, cz), (sx, 0.08, sz), METAL, 0.4, 0.9)
    d.add("Lava Hazard", (0, -0.6, 0), scale=(11.8, 1.0, 11.8), tags=["hazard"],
          collider=box_collider(sensor=True), script=script("scripts/hazard.spk", {"dps": 35.0}))
    for x, z in ((-3, -3), (3, -3), (-3, 3), (3, 3)):
        light(d, "Lava Glow", (x, 0.4, z), (1.0, 0.38, 0.1), 18.0, 11.0)
    # Bridge over the lava along X.
    solid(d, "Bridge", (0, -0.25, 0), (12.4, 0.5, 2.6), STONE, 0.7, 0.2, tags=["ground"])
    for z in (-1.25, 1.25):
        visual(d, "Bridge Trim", (0, 0.03, z), (12.4, 0.06, 0.1), (0.2, 0.05, 0.0), 0.5, 0.0, EMBER_SOFT, shadows=False)

    # --- Outer walls ------------------------------------------------------------
    H = 10.0
    for name, c, s in (
        ("Wall North", (0, H / 2, -30.5), (62, H, 1)),
        ("Wall South", (0, H / 2, 30.5), (62, H, 1)),
        ("Wall West", (-30.5, H / 2, 0), (1, H, 60)),
        ("Wall East", (30.5, H / 2, 0), (1, H, 60)),
    ):
        solid(d, name, c, s, STONE, 0.92)
        # Invisible barrier above the wall so rocket jumps cannot leave the arena.
        collider_only(d, name + " Barrier", (c[0], H + 15.0, c[2]), (s[0], 30.0, s[2]), friction=0.0)
    # Buttresses and ember trims along the walls.
    for k in range(-24, 25, 12):
        for side in (-1, 1):
            solid(d, "Buttress", (k, H / 2, side * 29.6), (1.6, H, 0.8), STONE_DARK, 0.9)
            solid(d, "Buttress", (side * 29.6, H / 2, k), (0.8, H, 1.6), STONE_DARK, 0.9)
    for side in (-1, 1):
        visual(d, "Wall Trim", (0, 0.35, side * 29.98), (60, 0.12, 0.04), (0.2, 0.05, 0), 0.5, 0.0, EMBER, shadows=False)
        visual(d, "Wall Trim", (side * 29.98, 0.35, 0), (0.04, 0.12, 60), (0.2, 0.05, 0), 0.5, 0.0, EMBER, shadows=False)
        visual(d, "Crown Trim", (0, H - 0.4, side * 29.98), (60, 0.2, 0.04), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT, shadows=False)
        visual(d, "Crown Trim", (side * 29.98, H - 0.4, 0), (0.04, 0.2, 60), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT, shadows=False)
    # Braziers on the side walls.
    for x, z in ((-29.4, -12), (-29.4, 12), (29.4, -12), (29.4, 12), (-12, 8.0), (12, 8.0)):
        if abs(z) == 8.0:
            continue
        visual(d, "Brazier", (x, 6.2, z), (0.6, 0.3, 0.6), METAL, 0.4, 0.9)
        visual(d, "Brazier Fire", (x, 6.45, z), (0.4, 0.25, 0.4), (1, 0.4, 0.1), 0.5, 0.0, EMBER, prim="Sphere", shadows=False)
        light(d, "Brazier Light", (x + (0.8 if x < 0 else -0.8), 6.6, z), (1.0, 0.5, 0.2), 22.0, 14.0)

    # --- Balconies (north and south) --------------------------------------------
    for side in (-1, 1):
        zc = side * 26.0
        tag = "N" if side < 0 else "S"
        solid(d, f"Balcony {tag}", (0, 3.7, zc), (44, 0.6, 8), STONE, 0.8, 0.1, tags=["ground"])
        visual(d, f"Balcony Edge {tag}", (0, 3.7, side * 22.0), (44, 0.62, 0.12), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT, shadows=False)
        # Railing with a gap in the middle (jump pad landing) and at the ramps.
        for x0, x1 in ((-16, -3), (3, 16)):
            solid(d, f"Railing {tag}", ((x0 + x1) / 2, 4.5, side * 22.4), (x1 - x0, 1.0, 0.4), STONE_DARK, 0.8)
        # Support columns.
        for x in (-12, -4, 4, 12):
            solid(d, f"Column {tag}", (x, 1.7, side * 22.6), (0.9, 3.4, 0.9), STONE_DARK, 0.85, 0.1)
        # Ramps from the floor (|z| = 10) up to the balcony edge (|z| = 22, y = 4).
        run, rise = 12.0, 4.0
        ang = math.degrees(math.atan2(rise, run))
        length = math.hypot(run, rise)
        rot = quat_axis((1, 0, 0), ang if side < 0 else -ang)
        normal = quat_rotate(rot, (0, 1, 0))
        for x in (-19, 19):
            mid = (x, rise / 2, side * (10 + run / 2))
            c = tuple(m - n * 0.25 for m, n in zip(mid, normal))
            solid(d, f"Ramp {tag}", c, (4, 0.5, length + 0.4), STONE, 0.75, 0.1, rot=rot, tags=["ground"])
            # Glowing guide strips on the ramp edges.
            for dx in (-1.9, 1.9):
                cc = tuple(m + n * 0.02 for m, n in zip(mid, normal))
                visual(d, "Ramp Strip", (cc[0] + dx, cc[1], cc[2]), (0.08, 0.04, length), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT,
                       rot=rot, shadows=False)
        # Warm lights under the balcony.
        for x in (-16, 0, 16):
            light(d, "Underlight", (x, 3.0, side * 27.0), (1.0, 0.55, 0.3), 10.0, 10.0)
        # Banner-like emissive slits in the back wall.
        for x in (-8, 8):
            visual(d, "Wall Slit", (x, 6.5, side * 29.97), (0.6, 3.5, 0.06), (0.3, 0.05, 0), 0.5, 0.0, EMBER, shadows=False)

    # --- Side towers (east and west) -----------------------------------------------
    for side in (-1, 1):
        tag = "W" if side < 0 else "E"
        solid(d, f"Tower {tag}", (side * 26.5, 1.25, 0), (7, 2.5, 10), STONE_DARK, 0.85, 0.1, tags=["ground"])
        visual(d, f"Tower Edge {tag}", (side * 23.0, 2.5, 0), (0.12, 0.06, 10), (0.2, 0.05, 0), 0.5, 0.0, EMBER, shadows=False)
        solid(d, f"Tower Crenel {tag}", (side * 23.3, 3.0, -4.2), (0.6, 1.0, 1.6), STONE, 0.85)
        solid(d, f"Tower Crenel {tag}", (side * 23.3, 3.0, 4.2), (0.6, 1.0, 1.6), STONE, 0.85)
        light(d, f"Tower Light {tag}", (side * 27.5, 4.2, 0), (1.0, 0.6, 0.3), 12.0, 9.0)

    # --- Pillars and cover ------------------------------------------------------------
    for x, z in ((-12, -12), (12, -12), (-12, 12), (12, 12)):
        solid(d, "Pillar", (x, 5, z), (2.6, 10, 2.6), STONE, 0.85, prim="Cylinder")
        visual(d, "Pillar Band", (x, 2.2, z), (2.75, 0.16, 2.75), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT, prim="Cylinder", shadows=False)
        visual(d, "Pillar Cap", (x, 9.9, z), (3.2, 0.4, 3.2), STONE_DARK, 0.8, prim="Cylinder")
    for x, z in ((-14, 0), (14, 0)):
        solid(d, "Obelisk", (x, 2.5, z), (1.4, 5, 1.4), STONE_DARK, 0.75, 0.2)
        visual(d, "Obelisk Rune", (x, 3.2, z), (1.45, 0.9, 1.45), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT, shadows=False)
    for x, z, sx, sz in ((-8, -17, 4, 0.8), (8, -17, 4, 0.8), (-8, 17, 4, 0.8), (8, 17, 4, 0.8),
                         (-24, -16, 0.8, 4), (24, -16, 0.8, 4), (-24, 16, 0.8, 4), (24, 16, 0.8, 4)):
        solid(d, "Cover", (x, 0.65, z), (sx, 1.3, sz), STONE_DARK, 0.85, 0.1)
        visual(d, "Cover Trim", (x, 1.31, z), (sx + 0.02, 0.03, sz + 0.02), (0.2, 0.05, 0), 0.5, 0.0, EMBER_SOFT, shadows=False)

    # --- Jump pads ------------------------------------------------------------------
    pads = (
        ("Pad East", (19.5, 0, 0), (7.0, 11.5, 0.0)),
        ("Pad West", (-19.5, 0, 0), (-7.0, 11.5, 0.0)),
        ("Pad North", (0, 0, -9.5), (0.0, 13.0, -13.0)),
        ("Pad South", (0, 0, 9.5), (0.0, 13.0, 13.0)),
    )
    for name, p, launch in pads:
        root = d.add(name, (p[0], 0.4, p[2]), scale=(2.0, 0.8, 2.0), tags=["jump_pad"],
                     collider=box_collider(sensor=True), script=script("scripts/jump_pad.spk", {"launch": launch}))
        visual(d, "Pad Base", (p[0], 0.05, p[2]), (2.4, 0.1, 2.4), METAL, 0.35, 0.9, prim="Cylinder")
        visual(d, "Pad Core", (p[0], 0.11, p[2]), (1.7, 0.04, 1.7), (0.05, 0.3, 0.4), 0.3, 0.0, CYAN, prim="Cylinder",
               shadows=False, tags=["pad_glow"])
        light(d, "Pad Light", (p[0], 0.8, p[2]), (0.3, 0.85, 1.0), 9.0, 6.0)

    # --- Spawn points -----------------------------------------------------------------
    ground_spawns = [(-24, 26), (24, 26), (-24, -26), (24, -26), (-26, 11), (26, 11), (-26, -11), (26, -11)]
    for x, z in ground_spawns:
        d.add("Spawn", (x, 1.2, z), tags=["spawn"])
        visual(d, "Spawn Sigil", (x, 0.02, z), (2.2, 0.03, 2.2), (0.15, 0.02, 0.02), 0.6, 0.0, (1.6, 0.15, 0.1),
               prim="Cylinder", shadows=False)
    for x, y, z in ((-10, 5.2, -26), (10, 5.2, 26)):
        d.add("Spawn", (x, y, z), tags=["spawn"])
    for x, y, z in ((-16, 8, 0), (16, 8, 0), (0, 9, -16), (0, 9, 16), (-20, 8, -20), (20, 8, 20)):
        d.add("Air Spawn", (x, y, z), tags=["spawn_air"])

    # --- Pickups ------------------------------------------------------------------------
    pickups = (
        ("health", (26.5, 2.5, 0)), ("health", (-26.5, 2.5, 0)), ("health", (0, 0, -19)), ("health", (0, 0, 19)),
        ("mega", (0, 0, 0)),
        ("armor", (0, 4.0, -27)), ("armor", (0, 4.0, 27)),
        ("ammo", (-9, 0, -9)), ("ammo", (9, 0, 9)), ("ammo", (-9, 0, 9)), ("ammo", (9, 0, -9)),
        ("rockets", (-27, 0, 26)), ("rockets", (27, 0, -26)),
    )
    styles = {
        "health": ((0.1, 0.5, 0.15), (0.4, 3.0, 0.8), "Cube", (0.45, 0.45, 0.45)),
        "mega": ((0.3, 0.1, 0.5), (2.5, 0.8, 4.0), "Sphere", (0.7, 0.7, 0.7)),
        "armor": ((0.5, 0.35, 0.05), (3.2, 2.0, 0.3), "Cube", (0.6, 0.6, 0.25)),
        "ammo": ((0.05, 0.3, 0.4), (0.3, 1.8, 2.4), "Cube", (0.5, 0.3, 0.35)),
        "rockets": ((0.4, 0.1, 0.02), (3.0, 0.9, 0.15), "Cylinder", (0.35, 0.6, 0.35)),
    }
    respawn = {"health": 20.0, "mega": 45.0, "armor": 30.0, "ammo": 18.0, "rockets": 25.0}
    for kind, (x, y, z) in pickups:
        color, em, prim, size = styles[kind]
        root = d.add(f"Pickup {kind}", (x, y + 0.7, z), tags=["pickup"],
                     collider=box_collider((0.7, 0.8, 0.7), sensor=True),
                     script=script("scripts/pickup.spk", {"kind": kind, "respawn": respawn[kind]}))
        visual(d, "Pickup Visual", (0, 0, 0), size, color, 0.4, 0.3, em, prim=prim, parent=root, shadows=False)
        visual(d, "Pickup Base", (x, y + 0.03, z), (1.3, 0.06, 1.3), METAL, 0.4, 0.8, prim="Cylinder")
        light(d, "Pickup Light", (0, 0.2, 0), tuple(min(1.0, c / 3.2) for c in em), 4.0, 3.5, parent=root)

    # --- Physics props --------------------------------------------------------------------
    crate_mat = material((0.25, 0.16, 0.1), 0.75, 0.0)
    for bx, bz in ((-27, -19), (27, 19), (-21, 27.5), (21, -27.5)):
        for k, (ox, oy, oz) in enumerate(((0, 0.5, 0), (1.05, 0.5, 0.1), (0.5, 1.5, 0.05))):
            d.add("Crate", (bx + ox, oy, bz + oz), tags=["prop"],
                  mesh_renderer=f"(mesh: Primitive(Cube), material: {crate_mat})",
                  rigid_body="(body_type: Dynamic, linear_damping: 0.1, angular_damping: 0.3)",
                  collider=box_collider(friction=0.7, extra=", density: 40.0"))
    for x, z in ((-16, -25), (16, 25), (-25, 5.5), (25, -5.5), (10, -8), (-10, 8)):
        barrel = d.add("Cinder Barrel", (x, 0.6, z), scale=(0.8, 1.2, 0.8), tags=["prop", "barrel", "damageable"],
                       mesh_renderer=mesh("Cylinder", material((0.35, 0.06, 0.03), 0.5, 0.4, (0.6, 0.1, 0.0))),
                       rigid_body="(body_type: Dynamic, linear_damping: 0.1, angular_damping: 0.4)",
                       collider="(shape: Cylinder(half_height: 0.5, radius: 0.5), friction: 0.8, density: 30.0)",
                       script=script("scripts/barrel.spk"))
        visual(d, "Barrel Band", (0, 0.3, 0), (1.04, 0.08, 1.04), (0.2, 0.05, 0), 0.5, 0.0, EMBER, prim="Cylinder",
               parent=barrel, shadows=False)

    # --- Ambient cinders -------------------------------------------------------------------
    d.add("Cinders", (0, 0, 0), script=script("scripts/cinders.spk", {"count": 48}))

    return d


SETTINGS = """  settings: (
    gravity: (0.0, -18.0, 0.0),
    environment: (
      hdri: "assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr",
      exposure_ev: 0.3219,
      tonemapping: Aces,
      ibl_intensity: 0.45,
      show_skybox: false,
      clear_color: (0.045, 0.014, 0.01),
      bloom: (enabled: true, threshold: 1.0, intensity: 0.3),
      ssao: (enabled: true, radius: 0.6, intensity: 1.2),
      shadows: (enabled: true, cascades: 4, resolution: 2048, max_distance: 70.0, pcf_radius: 1.5),
    ),
  ),"""


def write_scene():
    d = build_scene()
    text = (
        "#![enable(implicit_some)]\n"
        "// Cinderfall Arena - GENERATED by tools/build_arena.py; edit the generator, not this file.\n"
        "(\n  version: 1,\n  name: \"Cinderfall Arena\",\n"
        + SETTINGS
        + "\n  entities: [\n"
        + d.render_entities()
        + "\n  ],\n)\n"
    )
    path = os.path.join(ROOT, "scenes", "arena.scene.ron")
    with open(path, "w", newline="\n") as fh:
        fh.write(text)
    print(f"wrote {path} ({d.next_id - 1} entities)")


# ----------------------------------------------------------------- prefabs


def write_prefab(name, doc):
    text = (
        "#![enable(implicit_some)]\n"
        "// GENERATED by tools/build_arena.py.\n"
        "(\n  version: 1,\n  root: 1,\n  entities: [\n" + doc.render_entities() + "\n  ],\n)\n"
    )
    path = os.path.join(ROOT, "prefabs", f"{name}.prefab.ron")
    with open(path, "w", newline="\n") as fh:
        fh.write(text)
    print(f"wrote {path}")


def write_prefabs():
    # Rusher: hunched capsule body with glowing eyes and horns.
    d = Doc()
    root = d.add("Husk", tags=["enemy", "damageable", "rusher"],
                 mesh_renderer=mesh("Capsule", material((0.07, 0.055, 0.05), 0.75, 0.1, (0.05, 0.008, 0.0))),
                 rigid_body="(body_type: Dynamic, lock_rotations: true, can_sleep: false, linear_damping: 0.0)",
                 collider="(shape: Capsule(half_height: 0.5, radius: 0.45), friction: 0.0, friction_combine: Min, density: 50.0)",
                 scale=(0.9, 0.9, 0.9),
                 script=script("scripts/rusher.spk"))
    ASH = (0.06, 0.05, 0.045)
    # Hunched head pushed forward, glowing eye slits and horns.
    head = visual(d, "Head", (0, 0.92, -0.28), (0.6, 0.5, 0.6), ASH, 0.7, 0.1, prim="Sphere", parent=root)
    visual(d, "Eye L", (-0.15, 0.08, -0.44), (0.2, 0.12, 0.1), (1, 0.6, 0.2), 0.3, 0.0, (14, 5, 0.6), parent=head, shadows=False)
    visual(d, "Eye R", (0.15, 0.08, -0.44), (0.2, 0.12, 0.1), (1, 0.6, 0.2), 0.3, 0.0, (14, 5, 0.6), parent=head, shadows=False)
    visual(d, "Horn L", (-0.32, 0.45, 0.05), (0.14, 0.6, 0.14), (0.05, 0.045, 0.04), 0.5, 0.2, rot=quat_axis((0, 0, 1), 30), prim="Cone", parent=head)
    visual(d, "Horn R", (0.32, 0.45, 0.05), (0.14, 0.6, 0.14), (0.05, 0.045, 0.04), 0.5, 0.2, rot=quat_axis((0, 0, 1), -30), prim="Cone", parent=head)
    # Long arms with glowing claws.
    for side, name in ((-1, "L"), (1, "R")):
        arm = visual(d, f"Arm {name}", (side * 0.52, 0.1, -0.2), (0.16, 0.85, 0.16), ASH, 0.7, 0.1,
                     rot=quat_axis((1, 0, 0), 35), parent=root)
        visual(d, f"Claw {name}", (0, -0.55, 0), (1.2, 0.35, 1.2), (0.3, 0.08, 0.0), 0.5, 0.0, (6, 1.6, 0.2), prim="Cone",
               rot=quat_axis((1, 0, 0), 180), parent=arm, shadows=False)
    # Ember cracks across the chest.
    visual(d, "Core", (0, 0.15, -0.47), (0.34, 0.3, 0.08), (1, 0.4, 0.1), 0.4, 0.0, (5, 1.2, 0.1), prim="Sphere", parent=root, shadows=False)
    visual(d, "Crack", (0.08, -0.2, -0.48), (0.05, 0.4, 0.04), (1, 0.4, 0.1), 0.4, 0.0, (4, 0.9, 0.1), parent=root, shadows=False,
           rot=quat_axis((0, 0, 1), 20))
    write_prefab("husk", d)

    # Brute: the same script with heavier stats and a bigger body.
    d = Doc()
    root = d.add("Brute", tags=["enemy", "damageable", "rusher", "brute"],
                 mesh_renderer=mesh("Capsule", material((0.09, 0.08, 0.08), 0.45, 0.7, (0.04, 0.004, 0.0))),
                 rigid_body="(body_type: Dynamic, lock_rotations: true, can_sleep: false)",
                 collider="(shape: Capsule(half_height: 0.5, radius: 0.5), friction: 0.0, friction_combine: Min, density: 80.0)",
                 scale=(1.45, 1.45, 1.45),
                 script=script("scripts/rusher.spk", {"hp": 260.0, "speed": 4.6, "damage": 28.0, "score_value": 400,
                                                       "attack_range": 2.3, "knockback": 9.0}))
    visual(d, "Visor", (0, 0.55, -0.42), (0.6, 0.12, 0.12), (1, 0.3, 0.1), 0.3, 0.0, (10, 1.5, 0.2), parent=root, shadows=False)
    visual(d, "Pauldron L", (-0.55, 0.5, 0), (0.45, 0.35, 0.6), METAL, 0.35, 0.9, parent=root)
    visual(d, "Pauldron R", (0.55, 0.5, 0), (0.45, 0.35, 0.6), METAL, 0.35, 0.9, parent=root)
    visual(d, "Fist L", (-0.62, -0.25, -0.3), (0.32, 0.32, 0.32), METAL, 0.35, 0.9, parent=root)
    visual(d, "Fist R", (0.62, -0.25, -0.3), (0.32, 0.32, 0.32), METAL, 0.35, 0.9, parent=root)
    visual(d, "Core", (0, 0.05, -0.47), (0.35, 0.35, 0.1), (1, 0.4, 0.1), 0.4, 0.0, (4.5, 0.8, 0.1), prim="Sphere", parent=root, shadows=False)
    write_prefab("brute", d)

    # Drone: floating sphere with a ring, an eye and stabilizer fins.
    d = Doc()
    root = d.add("Wisp", tags=["enemy", "damageable", "drone"],
                 mesh_renderer=mesh("Sphere", material((0.2, 0.2, 0.22), 0.3, 0.9, (0, 0, 0))),
                 rigid_body="(body_type: Dynamic, lock_rotations: true, can_sleep: false, gravity_scale: 0.0, linear_damping: 0.5)",
                 collider="(shape: Sphere(radius: 0.5), friction: 0.2, density: 30.0)",
                 scale=(0.9, 0.9, 0.9),
                 script=script("scripts/drone.spk"))
    visual(d, "Eye", (0, 0, -0.42), (0.32, 0.32, 0.2), (0.2, 0.6, 1.0), 0.2, 0.0, (0.6, 2.5, 5.0), prim="Sphere", parent=root, shadows=False)
    visual(d, "Ring", (0, 0, 0), (1.35, 0.06, 1.35), (0.1, 0.1, 0.1), 0.3, 1.0, (0.2, 0.8, 1.6), prim="Cylinder", parent=root)
    visual(d, "Fin L", (-0.55, 0, 0.1), (0.35, 0.05, 0.25), METAL, 0.3, 0.9, parent=root)
    visual(d, "Fin R", (0.55, 0, 0.1), (0.35, 0.05, 0.25), METAL, 0.3, 0.9, parent=root)
    visual(d, "Thruster", (0, -0.45, 0), (0.25, 0.12, 0.25), (0.1, 0.3, 0.5), 0.3, 0.0, (0.4, 1.6, 3.0), prim="Cylinder", parent=root, shadows=False)
    write_prefab("wisp", d)

    # Player rocket: sensor body moved by physics; the script sweeps a ray ahead.
    d = Doc()
    root = d.add("Rocket", tags=["projectile"],
                 mesh_renderer=mesh("Capsule", material((0.3, 0.3, 0.3), 0.4, 0.8, (0.4, 0.1, 0.0)), False),
                 scale=(0.12, 0.16, 0.12),
                 rigid_body="(body_type: Dynamic, gravity_scale: 0.0, can_sleep: false, lock_rotations: true)",
                 collider="(shape: Sphere(radius: 1.0), is_sensor: true, density: 1.0)",
                 script=script("scripts/rocket.spk"))
    visual(d, "Rocket Flame", (0, -1.4, 0), (1.3, 1.6, 1.3), (1, 0.5, 0.1), 0.5, 0.0, (14, 5, 0.8), prim="Sphere", parent=root, shadows=False)
    light(d, "Rocket Light", (0, -2, 0), (1.0, 0.55, 0.2), 10.0, 6.0, parent=root)
    write_prefab("rocket", d)

    # Crate: plain dynamic prop.
    d = Doc()
    d.add("Crate", tags=["prop"], mesh_renderer=f"(mesh: Primitive(Cube), material: {material((0.25, 0.16, 0.1), 0.75, 0.0)})",
          rigid_body="(body_type: Dynamic, linear_damping: 0.1, angular_damping: 0.3)",
          collider=box_collider(friction=0.7, extra=", density: 40.0"))
    write_prefab("crate", d)

    # Drone bolt: slow glowing orb the player can dodge.
    d = Doc()
    root = d.add("Bolt", tags=["projectile", "enemy_bolt"],
                 mesh_renderer=mesh("Sphere", material((0.3, 0.8, 1.0), 0.3, 0.0, (2.0, 7.0, 12.0)), False),
                 scale=(0.32, 0.32, 0.32),
                 rigid_body="(body_type: Dynamic, gravity_scale: 0.0, can_sleep: false, lock_rotations: true)",
                 collider="(shape: Sphere(radius: 0.5), is_sensor: true, density: 1.0)",
                 script=script("scripts/bolt.spk"))
    light(d, "Bolt Light", (0, 0, 0), (0.3, 0.7, 1.0), 6.0, 5.0, parent=root)
    write_prefab("bolt", d)

    # Explosion: fireball + flash light; the script applies damage and impulses.
    d = Doc()
    d.add("Explosion", tags=["fx"],
          mesh_renderer=mesh("Sphere", material((1, 0.5, 0.1), 0.5, 0.0, (9.0, 4.2, 0.25)), False),
          point_light="(color: (1.0, 0.55, 0.2), intensity: 160.0, range: 16.0)",
          script=script("scripts/explosion.spk"))
    write_prefab("explosion", d)

    # Generic fading effect pieces (driven by fx.spk).
    for name, prim, color, em, size in (
        ("spark", "Cube", (1, 0.7, 0.3), (10, 5, 1.5), (0.05, 0.05, 0.05)),
        ("ember", "Cube", (1, 0.3, 0.05), (8, 1.8, 0.2), (0.09, 0.09, 0.09)),
        ("tracer", "Cube", (1, 0.85, 0.6), (12, 8, 3), (0.04, 0.04, 1.0)),
        ("bluespark", "Cube", (0.3, 0.7, 1), (1.5, 5, 10), (0.06, 0.06, 0.06)),
        ("gib", "Cube", (0.15, 0.06, 0.04), (1.6, 0.3, 0.0), (0.2, 0.2, 0.2)),
        ("ring", "Cylinder", (1, 0.3, 0.1), (6, 1.2, 0.2), (1.0, 0.05, 1.0)),
        ("portal", "Cylinder", (0.6, 0.05, 0.05), (8, 0.6, 0.4), (2.4, 0.05, 2.4)),
        ("flash", "Sphere", (1, 0.9, 0.7), (20, 14, 8), (0.4, 0.4, 0.4)),
    ):
        d = Doc()
        d.add(name.capitalize(), scale=size, tags=["fx"], mesh_renderer=mesh(prim, material(color, 0.6, 0.0, em), False),
              script=script("scripts/fx.spk"))
        write_prefab(name, d)

    # Smoke: alpha-blended puffs that rise and fade (driven by smoke.spk).
    d = Doc()
    d.add("Smoke", scale=(0.9, 0.9, 0.9), tags=["fx"],
          mesh_renderer="(mesh: Primitive(Sphere), material: (base_color: (0.16, 0.14, 0.13, 0.5), "
                        "metallic: 0.0, roughness: 1.0, alpha_mode: Blend), cast_shadows: false)",
          script=script("scripts/smoke.spk"))
    write_prefab("smoke", d)


if __name__ == "__main__":
    write_scene()
    write_prefabs()
