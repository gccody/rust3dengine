#!/usr/bin/env python3
"""Writes scenes/main.scene.ron and prefabs/car.prefab.ron for Apex Drift.

Run from anywhere:  python3 projects/racer/tools/gen_scene.py

The track itself is generated at play time by scripts/race.spk from a spline
of control points; this file only authors what must exist in the editor:
the race director, chase camera, sun, ground and the four cars (one player,
three AI rivals) built from primitives.
"""

import math
import os

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")


def f(x):
    return f"{x:.6f}".rstrip("0").rstrip(".") if "." in f"{x:.6f}" else str(x)


def v3(v):
    return "(" + ", ".join(f"{float(c):.4f}" for c in v) + ")"


def v4(v):
    return "(" + ", ".join(f"{float(c):.6f}" for c in v) + ")"


def quat_axis(axis, angle):
    s = math.sin(angle / 2)
    return (axis[0] * s, axis[1] * s, axis[2] * s, math.cos(angle / 2))


IDENT = (0.0, 0.0, 0.0, 1.0)


def material(color, metallic=0.0, roughness=0.5, emissive=(0, 0, 0), strength=1.0):
    return (
        f"(base_color: {v4(tuple(color) + (1.0,))}, metallic: {metallic}, roughness: {roughness}, "
        f"emissive: {v3(emissive)}, emissive_strength: {strength})"
    )


class Ent:
    def __init__(self, id, name, **kw):
        self.id = id
        self.name = name
        self.kw = kw

    def ron(self):
        kw = self.kw
        lines = [f"      id: {self.id},", f'      name: "{self.name}",']
        if "parent" in kw:
            lines.append(f"      parent: {kw['parent']},")
        if "tags" in kw:
            lines.append("      tags: [" + ", ".join(f'"{t}"' for t in kw["tags"]) + "],")
        pos = kw.get("pos", (0, 0, 0))
        rot = kw.get("rot", IDENT)
        scl = kw.get("scale", (1, 1, 1))
        lines.append(f"      transform: (translation: {v3(pos)}, rotation: {v4(rot)}, scale: {v3(scl)}),")
        for key in ("camera", "directional_light", "rigid_body", "collider", "audio_listener", "script"):
            if key in kw:
                lines.append(f"      {key}: {kw[key]},")
        if "mesh" in kw:
            mesh, mat = kw["mesh"]
            shadows = kw.get("cast_shadows", True)
            visible = kw.get("visible", True)
            lines.append(
                f"      mesh_renderer: (mesh: Primitive({mesh}), material: {mat}, "
                f"cast_shadows: {str(shadows).lower()}, visible: {str(visible).lower()}),"
            )
        return "    (\n" + "\n".join(lines) + "\n    ),"


# Wheel mounts (local): x, y, z. -Z is forward.
MOUNTS = [(-0.8, -0.1, -1.2), (0.8, -0.1, -1.2), (-0.8, -0.1, 1.15), (0.8, -0.1, 1.15)]
WHEEL_NAMES = ["WheelFL", "WheelFR", "WheelRL", "WheelRR"]


def car_entities(base, name, color, accent, ai, pos, yaw, driver):
    rot = quat_axis((0, 1, 0), yaw)
    body = material(color, 0.55, 0.28)
    dark = material((0.03, 0.03, 0.035), 0.2, 0.6)
    glass = material((0.02, 0.03, 0.05), 0.9, 0.08)
    out = [
        Ent(
            base,
            name,
            tags=["car"],
            pos=pos,
            rot=rot,
            rigid_body="(body_type: Dynamic, linear_damping: 0.02, angular_damping: 0.8, ccd: true, can_sleep: false)",
            collider="(shape: Box(half_extents: (0.85, 0.32, 1.7)), friction: 0.2, restitution: 0.05, density: 175.0)",
            script=(
                '(path: "scripts/car.spk", fields: {"ai": Bool(' + str(ai).lower() + '), '
                f'"color": Vec3({v3(color)}), "driver": Str("{driver}")}})'
            ),
        )
    ]
    i = base + 1

    def child(name, mesh, mat, p, s, r=IDENT, **kw):
        nonlocal i
        out.append(Ent(i, name, parent=base, pos=p, scale=s, rot=r, mesh=(mesh, mat), **kw))
        i += 1
        return i - 1

    child("Body", "Cube", body, (0, -0.06, 0.05), (1.7, 0.42, 3.5))
    child("Nose", "Cube", body, (0, -0.14, -1.95), (1.45, 0.26, 0.7), quat_axis((1, 0, 0), 0.12))
    child("Cabin", "Cube", glass, (0, 0.3, 0.3), (1.2, 0.36, 1.45))
    child("Stripe", "Cube", material(accent, 0.3, 0.35), (0, 0.155, -0.15), (0.42, 0.02, 3.45))
    child("Wing", "Cube", material(accent, 0.3, 0.4), (0, 0.58, 1.62), (1.85, 0.07, 0.48))
    child("StrutL", "Cube", dark, (-0.55, 0.36, 1.62), (0.08, 0.38, 0.22))
    child("StrutR", "Cube", dark, (0.55, 0.36, 1.62), (0.08, 0.38, 0.22))
    child("Bumper", "Cube", dark, (0, -0.24, 1.82), (1.6, 0.16, 0.12))
    head = material((0.9, 0.9, 0.85), 0.0, 0.2, (3.0, 2.9, 2.5), 1.0)
    child("HeadL", "Cube", head, (-0.52, -0.05, -2.31), (0.36, 0.1, 0.05), cast_shadows=False)
    child("HeadR", "Cube", head, (0.52, -0.05, -2.31), (0.36, 0.1, 0.05), cast_shadows=False)
    tail = material((0.6, 0.02, 0.02), 0.0, 0.3, (1.5, 0.04, 0.03), 1.0)
    child("TailLights", "Cube", tail, (0, 0.02, 1.81), (1.4, 0.09, 0.04), cast_shadows=False)
    flame = material((1.0, 0.5, 0.1), 0.0, 0.5, (6.0, 2.2, 0.4), 1.0)
    child("Flame", "Cone", flame, (0, -0.1, 2.25), (0.34, 0.9, 0.34), quat_axis((1, 0, 0), math.pi / 2),
          cast_shadows=False, visible=False)
    spark = material((0.3, 0.6, 1.0), 0.0, 0.5, (1.5, 4.0, 8.0), 1.0)
    child("SparkL", "Sphere", spark, (-0.92, -0.62, 1.4), (0.22, 0.22, 0.22), cast_shadows=False, visible=False)
    child("SparkR", "Sphere", spark, (0.92, -0.62, 1.4), (0.22, 0.22, 0.22), cast_shadows=False, visible=False)
    tire = material((0.025, 0.025, 0.03), 0.0, 0.92)
    rim = material((0.75, 0.76, 0.8), 1.0, 0.25)
    for name, (x, y, z) in zip(WHEEL_NAMES, MOUNTS):
        wid = child(name, "Cylinder", tire, (x, y - 0.28, z), (0.68, 0.32, 0.68), quat_axis((0, 0, 1), math.pi / 2))
        out.append(Ent(i, "Spoke", parent=wid, pos=(0, 0, 0), scale=(0.16, 1.08, 0.86), mesh=("Cube", rim)))
        i += 1
    return out


CARS = [
    ("Player", (0.95, 0.12, 0.08), (1.0, 0.85, 0.2), False, "You"),
    ("Rival Blue", (0.08, 0.3, 0.95), (0.9, 0.9, 0.95), True, "Volt"),
    ("Rival Green", (0.1, 0.75, 0.25), (0.05, 0.05, 0.05), True, "Moss"),
    ("Rival Gold", (0.95, 0.65, 0.08), (0.1, 0.1, 0.12), True, "Blaze"),
]


def scene():
    ents = [
        Ent(1, "Race", script='(path: "scripts/race.spk")'),
        Ent(
            2,
            "Chase Camera",
            pos=(0, 4, 20),
            camera="(fov_y_degrees: 64.0, near: 0.2, far: 1500.0, primary: true)",
            audio_listener="(volume: 1.0)",
            script='(path: "scripts/chase_cam.spk")',
        ),
        Ent(
            3,
            "Sun",
            pos=(0, 50, 0),
            rot=(-0.35, 0.3, 0.1, 0.88),
            directional_light="(color: (1.0, 0.95, 0.86), intensity: 3.2, cast_shadows: true)",
        ),
        Ent(
            4,
            "Ground",
            tags=["grass"],
            pos=(120, -0.5, -80),
            scale=(1600, 1, 1600),
            mesh=("Cube", material((0.16, 0.36, 0.11), 0.0, 0.95)),
            rigid_body="(body_type: Fixed)",
            collider="(shape: Box(half_extents: (0.5, 0.5, 0.5)), friction: 0.9)",
        ),
    ]
    for k, (name, color, accent, ai, driver) in enumerate(CARS):
        # Grid slots behind the start line (race.spk re-places the cars).
        x = -3.0 if k % 2 == 0 else 3.0
        z = 8.0 + k * 6.0
        ents += car_entities(10 + k * 40, name, color, accent, ai, (x, 0.75, z), 0.0, driver)
    text = [
        "#![enable(implicit_some)]",
        "// Apex Drift - generated by tools/gen_scene.py. The circuit is built at",
        "// play time by scripts/race.spk from a spline of control points.",
        "(",
        "  version: 1,",
        '  name: "Apex Drift",',
        "  settings: (",
        "    gravity: (0.0, -12.0, 0.0),",
        "    environment: (",
        '      hdri: "assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr",',
        "      exposure_ev: -0.2345,",
        "      tonemapping: AgX,",
        "      ibl_intensity: 0.75,",
        "      show_skybox: true,",
        "      bloom: (enabled: true, threshold: 1.2, intensity: 0.14),",
        "      ssao: (enabled: true, radius: 0.6, intensity: 0.9),",
        "      shadows: (enabled: true, cascades: 4, resolution: 2048, max_distance: 140.0, pcf_radius: 1.5),",
        "    ),",
        "  ),",
        "  entities: [",
    ]
    text += [e.ron() for e in ents]
    text += ["  ],", ")", ""]
    with open(os.path.join(ROOT, "scenes", "main.scene.ron"), "w") as fh:
        fh.write("\n".join(text))

    # The player car as a reusable prefab (root id 1).
    car = car_entities(1, "Car", (0.8, 0.8, 0.82), (0.1, 0.1, 0.1), True, (0, 0, 0), 0.0, "Guest")
    ptext = ["#![enable(implicit_some)]", "(", "  version: 1,", "  root: 1,", "  entities: ["]
    ptext += [e.ron() for e in car]
    ptext += ["  ],", ")", ""]
    with open(os.path.join(ROOT, "prefabs", "car.prefab.ron"), "w") as fh:
        fh.write("\n".join(ptext))
    print("wrote scene with", len(ents), "entities and car prefab with", len(car))


if __name__ == "__main__":
    os.makedirs(os.path.join(ROOT, "scenes"), exist_ok=True)
    os.makedirs(os.path.join(ROOT, "prefabs"), exist_ok=True)
    scene()
