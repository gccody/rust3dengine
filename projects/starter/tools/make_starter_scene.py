#!/usr/bin/env python3
"""Generates scenes/main.scene.ron: the starter level new projects begin with.

A small grassy island under a warm evening sun: a player capsule, a follow
camera, eight coins (some on stepping stones you jump onto), a few crates
and lanterns, and a HUD that counts coins and shows the win / fall-off
message. The editor's "Starter game" template ships this scene and the
scripts next to it (crates/ember-editor/src/templates.rs embeds them).

Run from the project directory: python3 tools/make_starter_scene.py
"""

import math
import os

entities = []
ids = {}


def num(x):
    return repr(round(float(x), 6))


def vec(*xs):
    return "(" + ", ".join(num(x) for x in xs) + ")"


def quat_y(deg):
    a = math.radians(deg) / 2
    return (0.0, math.sin(a), 0.0, math.cos(a))


def quat_x(deg):
    a = math.radians(deg) / 2
    return (math.sin(a), 0.0, 0.0, math.cos(a))


def quat_mul(a, b):
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return (
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    )


def look_rotation(eye, target):
    """Quaternion turning local -Z towards target (Y up)."""
    fx, fy, fz = (target[i] - eye[i] for i in range(3))
    yaw = math.degrees(math.atan2(-fx, -fz))
    pitch = math.degrees(math.atan2(fy, math.hypot(fx, fz)))
    return quat_mul(quat_y(yaw), quat_x(pitch))


def transform(pos, rot=(0.0, 0.0, 0.0, 1.0), scale=(1.0, 1.0, 1.0)):
    return f"(translation: {vec(*pos)}, rotation: {vec(*rot)}, scale: {vec(*scale)})"


def material(color, roughness=0.8, metallic=0.0, emissive=None, strength=1.0):
    s = f"base_color: {vec(*color, 1.0)}, metallic: {num(metallic)}, roughness: {num(roughness)}"
    if emissive is not None:
        s += f", emissive: {vec(*emissive)}, emissive_strength: {num(strength)}"
    return f"({s})"


def mesh(prim, mat, shadows=True):
    extra = "" if shadows else ", cast_shadows: false"
    return f"(mesh: Primitive({prim}), material: {mat}{extra})"


def ent(name, parent=None, **components):
    eid = len(entities) + 1
    ids[name] = eid
    comps = [("name", f'"{name}"')]
    if parent is not None:
        pid = parent if isinstance(parent, int) else ids[parent]
        comps.append(("parent", str(pid)))
    comps += list(components.items())
    entities.append((eid, comps))
    return eid


FIXED = "(body_type: Fixed)"


def box_collider():
    return "(shape: Box(half_extents: (0.5, 0.5, 0.5)), friction: 0.6)"


def group(name, pos=(0.0, 0.0, 0.0), parent=None):
    """An empty entity that keeps the hierarchy tidy."""
    return ent(name, parent, transform=transform(pos))


def block(name, parent, pos, size, color, roughness=0.85, rot=(0.0, 0.0, 0.0, 1.0)):
    ent(
        name,
        parent,
        transform=transform(pos, rot, size),
        mesh_renderer=mesh("Cube", material(color, roughness)),
        rigid_body=FIXED,
        collider=box_collider(),
    )


# ---- camera, light, player ------------------------------------------------

PLAYER_START = (0.0, 1.0, 5.0)
CAMERA_OFFSET = (0.0, 5.0, 9.0)
cam_pos = tuple(PLAYER_START[i] + CAMERA_OFFSET[i] for i in range(3))
cam_target = (PLAYER_START[0], PLAYER_START[1] + 1.0, PLAYER_START[2])
ent(
    "Main Camera",
    transform=transform(cam_pos, look_rotation(cam_pos, cam_target)),
    camera="(fov_y_degrees: 55.0, near: 0.1, far: 200.0, primary: true)",
    audio_listener="(volume: 1.0)",
    script='(path: "scripts/follow_camera.spk", fields: {"target": Entity(3), "offset": Vec3((0.0, 5.0, 9.0))})',
)
sun_pos = (-8.0, 12.0, 6.0)
ent(
    "Sun",
    transform=transform(sun_pos, look_rotation(sun_pos, (0.0, 0.0, 0.0))),
    directional_light="(color: (1.0, 0.9, 0.78), intensity: 4.0, cast_shadows: true)",
)
ent(
    "Player",
    tags='["player"]',
    transform=transform(PLAYER_START),
    mesh_renderer=mesh("Capsule", material((0.22, 0.5, 0.95), 0.35)),
    # A kinematic character: the character controller walks it up steps
    # and slopes (scripts/player.spk calls walk() and jump()).
    rigid_body="(body_type: KinematicPosition)",
    collider="(shape: Capsule(half_height: 0.5, radius: 0.5))",
    character_controller="()",
    script='(path: "scripts/player.spk")',
)
assert ids["Player"] == 3, "the camera's target field refers to entity 3"

# ---- the island -----------------------------------------------------------

group("Level")
ent(
    "Island",
    "Level",
    transform=transform((0.0, -0.5, 0.0), scale=(22.0, 1.0, 22.0)),
    mesh_renderer=mesh("Cube", material((0.28, 0.55, 0.18), 0.95)),
    rigid_body=FIXED,
    collider=box_collider(),
)
ent(
    "Cliff",
    "Level",
    transform=transform((0.0, -3.0, 0.0), scale=(21.0, 4.0, 21.0)),
    mesh_renderer=mesh("Cube", material((0.45, 0.36, 0.28), 0.95)),
)
ent(
    "Start Pad",
    "Level",
    transform=transform((0.0, 0.01, 5.0), scale=(3.0, 0.02, 3.0)),
    mesh_renderer=mesh("Cylinder", material((0.78, 0.74, 0.66), 0.7), shadows=False),
)
ent(
    "Sea",
    "Level",
    transform=transform((0.0, -6.0, 0.0), scale=(400.0, 1.0, 400.0)),
    mesh_renderer=mesh("Plane", material((0.12, 0.32, 0.42), 0.15, 0.0), shadows=False),
)

# Stepping stones up to a lookout, and a wall to jump over.
block("Stone 1", "Level", (5.0, 0.3, -1.5), (2.5, 0.6, 2.5), (0.6, 0.6, 0.62))
block("Stone 2", "Level", (7.0, 0.6, -4.5), (2.5, 1.2, 2.5), (0.56, 0.56, 0.6))
block("Lookout", "Level", (4.0, 0.9, -7.5), (3.5, 1.8, 3.5), (0.52, 0.52, 0.56))
block("Low Wall", "Level", (-4.5, 0.4, -2.0), (6.0, 0.8, 0.6), (0.62, 0.55, 0.45))

# Steps (0.2 m risers) up to Stone 1 from the south, and a 35 degree ramp up
# to the lookout from the west: the character controller walks up both.
STEP_RISE = 0.2
STEP_RUN = 0.3
for i in range(2):
    h = STEP_RISE * (i + 1)
    z = -0.25 + STEP_RUN * (2 - i) - STEP_RUN / 2
    block(f"Step {i + 1}", "Level", (5.0, h / 2, z), (2.5, h, STEP_RUN), (0.66, 0.66, 0.68))

RAMP_DEGREES = 35.0
LOOKOUT_WEST = 4.0 - 3.5 / 2
LOOKOUT_TOP = 1.8
ramp_len = LOOKOUT_TOP / math.sin(math.radians(RAMP_DEGREES))
ramp_thick = 0.2
a = math.radians(RAMP_DEGREES)
foot_x = LOOKOUT_WEST - ramp_len * math.cos(a)
ramp_centre = (
    foot_x + ramp_len / 2 * math.cos(a) + ramp_thick / 2 * math.sin(a),
    ramp_len / 2 * math.sin(a) - ramp_thick / 2 * math.cos(a),
    -7.5,
)
quat_z = (0.0, 0.0, math.sin(a / 2), math.cos(a / 2))
block("Ramp", "Level", ramp_centre, (ramp_len, ramp_thick, 2.0), (0.6, 0.58, 0.55), rot=quat_z)

group("Props")
for i, (x, z, r) in enumerate([(-6.5, 4.5, 20.0), (-7.5, 3.0, -10.0), (6.5, 6.0, 35.0)]):
    block(f"Crate {i + 1}", "Props", (x, 0.45, z), (0.9, 0.9, 0.9), (0.66, 0.45, 0.27), 0.7, quat_y(r))

# Trees: a trunk and a cone of leaves, solid so the player walks around them.
for i, (x, z, h) in enumerate([(-7.0, -7.0, 1.0), (-3.0, -8.0, 1.25), (8.0, 2.5, 0.9), (-8.5, -2.5, 1.1)]):
    tree = group(f"Tree {i + 1}", (x, 0.0, z), "Props")
    ent(
        "Trunk",
        tree,
        transform=transform((0.0, 0.6 * h, 0.0), scale=(0.35, 1.2 * h, 0.35)),
        mesh_renderer=mesh("Cylinder", material((0.4, 0.27, 0.17), 0.9)),
        rigid_body=FIXED,
        collider="(shape: Cylinder(half_height: 0.5, radius: 0.5))",
    )
    ent(
        "Leaves",
        tree,
        transform=transform((0.0, 2.1 * h, 0.0), scale=(1.8 * h, 2.2 * h, 1.8 * h)),
        mesh_renderer=mesh("Cone", material((0.18, 0.42, 0.2), 0.9)),
    )

# Lanterns: warm point lights on posts.
for i, (x, z) in enumerate([(-2.5, 6.5), (2.5, 6.5), (6.0, -7.0)]):
    lantern = group(f"Lantern {i + 1}", (x, 0.0, z), "Props")
    ent(
        "Post",
        lantern,
        transform=transform((0.0, 0.6, 0.0), scale=(0.15, 1.2, 0.15)),
        mesh_renderer=mesh("Cylinder", material((0.15, 0.14, 0.13), 0.6)),
        rigid_body=FIXED,
        collider="(shape: Cylinder(half_height: 0.5, radius: 0.5))",
    )
    ent(
        "Light",
        lantern,
        transform=transform((0.0, 1.35, 0.0), scale=(0.3, 0.3, 0.3)),
        mesh_renderer=mesh("Sphere", material((1.0, 0.8, 0.5), 0.4, 0.0, (1.0, 0.65, 0.3), 3.0), shadows=False),
        point_light="(color: (1.0, 0.7, 0.4), intensity: 6.0, range: 7.0)",
    )

# ---- coins ----------------------------------------------------------------

COIN_SPOTS = [
    (-2.0, 1.0, 1.0),
    (2.0, 1.0, 1.0),
    (0.0, 1.0, -3.0),
    (-6.0, 1.0, -5.0),
    (5.0, 1.6, -1.5),   # on Stone 1
    (7.0, 2.2, -4.5),   # on Stone 2
    (4.0, 2.8, -7.5),   # on the lookout
    (-4.5, 1.8, -2.0),  # over the low wall
]
group("Coins")
for i, pos in enumerate(COIN_SPOTS):
    ent(
        f"Coin {i + 1}",
        "Coins",
        tags='["coin"]',
        transform=transform(pos, quat_x(90.0), (0.7, 0.12, 0.7)),
        mesh_renderer=mesh("Cylinder", material((1.0, 0.68, 0.12), 0.25, 1.0, (1.0, 0.5, 0.05), 0.9)),
        collider="(shape: Cylinder(half_height: 0.5, radius: 0.5), is_sensor: true)",
        script='(path: "scripts/coin.spk")',
    )

# ---- HUD ------------------------------------------------------------------

OUTLINE = "outline_width: 2.0, outline_color: (0.0, 0.0, 0.0, 0.6)"
ent(
    "HUD",
    ui_canvas="(sort_order: 0)",
    script=f'(path: "scripts/game.spk", fields: {{"player": Entity({ids["Player"]})}})',
)
ent(
    "Coins Text",
    "HUD",
    ui_rect="(anchor_min: (0.0, 0.0), anchor_max: (0.0, 0.0), pivot: (0.0, 0.0), position: (48.0, 36.0), size: (600.0, 70.0))",
    ui_text=f'(text: "Coins  0 / {len(COIN_SPOTS)}", size: 52.0, color: (1.0, 0.86, 0.4, 1.0), align: Left, valign: Middle, wrap: false, {OUTLINE})',
)
ent(
    "Message Text",
    "HUD",
    ui_rect="(anchor_min: (0.5, 0.5), anchor_max: (0.5, 0.5), pivot: (0.5, 0.5), position: (0.0, -60.0), size: (1400.0, 260.0), visible: false)",
    ui_text=f'(text: "You win!", size: 96.0, align: Center, valign: Middle, wrap: true, {OUTLINE})',
)
ent(
    "Help Text",
    "HUD",
    ui_rect="(anchor_min: (0.5, 1.0), anchor_max: (0.5, 1.0), pivot: (0.5, 1.0), position: (0.0, -30.0), size: (1400.0, 50.0))",
    ui_text=f'(text: "WASD / arrows move    Space jumps    R restarts", size: 30.0, color: (1.0, 1.0, 1.0, 0.85), align: Center, valign: Middle, wrap: false, {OUTLINE})',
)


def main():
    lines = [
        "#![enable(implicit_some)]",
        "// The starter level, generated by tools/make_starter_scene.py (edit that, not this).",
        "// Collect every coin to win; falling off the island loses; R restarts.",
        "(",
        "  version: 1,",
        '  name: "Starter",',
        "  settings: (",
        "    gravity: (0.0, -9.81, 0.0),",
        "    environment: (",
        "      exposure_ev: 0.0,",
        "      tonemapping: Aces,",
        "      ibl_intensity: 0.6,",
        "      sky_intensity: 1.3,",
        "      sky_tint: (0.85, 0.95, 1.15),",
        "      show_skybox: true,",
        "      bloom: (enabled: true, threshold: 1.0, intensity: 0.12),",
        "      ssao: (enabled: true, radius: 0.5, intensity: 1.0, direct_lighting: 0.25),",
        "      shadows: (enabled: true, cascades: 3, resolution: 2048, max_distance: 50.0, pcf_radius: 1.5),",
        "      fog: (enabled: true, mode: Exponential, color: (0.7, 0.75, 0.82), density: 0.004, start: 20.0, sky_tint: 0.6, sun_scattering: 0.3, max_opacity: 0.85),",
        "      grading: (temperature: 3.0, contrast: 1.12, saturation: 1.2, vignette_intensity: 0.2, vignette_smoothness: 0.55),",
        "      msaa_samples: 4,",
        "      fxaa: false,",
        "    ),",
        "  ),",
        "  entities: [",
    ]
    for eid, comps in entities:
        lines.append("    (")
        lines.append(f"      id: {eid},")
        for k, v in comps:
            lines.append(f"      {k}: {v},")
        lines.append("    ),")
    lines += ["  ],", ")", ""]
    os.makedirs("scenes", exist_ok=True)
    with open(os.path.join("scenes", "main.scene.ron"), "w") as f:
        f.write("\n".join(lines))


if __name__ == "__main__":
    main()
