#!/usr/bin/env python3
"""Writes the scenes and prefabs of the TPS demo port.

    python3 projects/tps_demo/tools/make_scene.py

Run tools/make_assets.py first: it converts the models and writes the
node data (tools/data/*.json) this script reads. Everything here is
transcribed from Godot's demo (level/level.tscn and the level pieces it
instances, level/geometry/environment.tres, player/player.tscn,
enemies/red_robot/red_robot.tscn, menu/settings.gd defaults): node
transforms, colliders and their layers, lights, the environment, the
characters' rigs.

Outputs:

* scenes/level.scene.ron       the level with the player and the robots
* scenes/benchmark.scene.ron   the level played by scripts/bench.spk
* prefabs/*.prefab.ron         player, red robot, bullet, effects
"""

import functools
import json
import math
import os
import re
import struct

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
DATA = os.path.join(ROOT, "tools", "data")

# Godot energy -> Ember intensity. Ember's point and spot lights fall off
# with the inverse square of the distance; Godot's with distance^-attenuation
# (omni_attenuation / spot_attenuation, 1 by default). projects/brackeys3d
# calibrated a factor of 3 for attenuation 1, i.e. both agree at 3 m; the
# same reference distance gives 3^(2 - attenuation) in general (1 for the
# physically falling-off lights of this demo).
MATCH_DISTANCE = 3.0


def light_intensity(energy, attenuation):
    return energy * MATCH_DISTANCE ** (2.0 - attenuation)

# Godot's ambient colour hardly shows: the VoxelGI covering the level
# replaces it. Ember gets the bounce light from the baked irradiance volume
# and keeps a trace of the ambient colour for what the volume misses.
AMBIENT = 0.15
# Depth fog: Godot's 0.002 lifts the dark walls of its frames by a few
# levels; Ember's exponential fog of the same density by ten times more.
FOG_DENSITY = 0.0002
# Probes of the irradiance volume standing in for Godot's VoxelGI.
GI_PROBES = (24, 10, 24)
# Brightness of the baked bounce light (Godot's VoxelGI is dimmer than a
# full multi-bounce capture of the same lights).
GI_INTENSITY = 1.0

LEVEL_PIECES = ["core", "structure", "props", "lights"]
COLLISION = "assets/models/collision.glb"
# Meshes of the level pieces from this many triangles draw through their
# generated levels of detail (tools/make_assets.py LOD_MODELS): coarser ones
# as they get smaller on screen, and reflection probe and irradiance captures
# pick their own level by distance. Smaller meshes would gain little for the
# selection a `lod` costs every frame. Godot gives every mesh levels.
LOD_MIN_TRIANGLES = 1000

# ------------------------------------------------------------------ math


def srgb(c):
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def lin(rgb):
    return tuple(srgb(c) for c in rgb)


def quat_from_matrix(m):
    """Unit quaternion (x, y, z, w) of a 3x3 rotation matrix m[row][col]."""
    t = m[0][0] + m[1][1] + m[2][2]
    if t > 0:
        s = math.sqrt(t + 1.0) * 2
        q = ((m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, 0.25 * s)
    elif m[0][0] > m[1][1] and m[0][0] > m[2][2]:
        s = math.sqrt(1.0 + m[0][0] - m[1][1] - m[2][2]) * 2
        q = (0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s)
    elif m[1][1] > m[2][2]:
        s = math.sqrt(1.0 + m[1][1] - m[0][0] - m[2][2]) * 2
        q = ((m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s)
    else:
        s = math.sqrt(1.0 + m[2][2] - m[0][0] - m[1][1]) * 2
        q = ((m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s, (m[1][0] - m[0][1]) / s)
    n = math.sqrt(sum(c * c for c in q))
    q = tuple(c / n for c in q)
    return q if q[3] >= 0 else tuple(-c for c in q)


def mat_mul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(4)) for j in range(4)] for i in range(4)]


def trs_matrix(t=(0, 0, 0), r=(0, 0, 0, 1), s=(1, 1, 1)):
    x, y, z, w = r
    rot = [
        [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
        [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
        [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)],
    ]
    return [[rot[i][j] * s[j] for j in range(3)] + [t[i]] for i in range(3)] + [[0, 0, 0, 1]]


def col_major(v):
    """4x4 row-indexed matrix of a column-major list of 16 numbers."""
    return [[v[c * 4 + r] for c in range(4)] for r in range(4)]


def decompose(m):
    """(translation, rotation, scale) of an affine matrix without shear."""
    t = (m[0][3], m[1][3], m[2][3])
    s = [math.sqrt(sum(m[r][c] ** 2 for r in range(3))) for c in range(3)]
    rot = [[m[r][c] / s[c] for c in range(3)] for r in range(3)]
    det = (
        rot[0][0] * (rot[1][1] * rot[2][2] - rot[1][2] * rot[2][1])
        - rot[0][1] * (rot[1][0] * rot[2][2] - rot[1][2] * rot[2][0])
        + rot[0][2] * (rot[1][0] * rot[2][1] - rot[1][1] * rot[2][0])
    )
    if det < 0:
        s[0] = -s[0]
        for r in range(3):
            rot[r][0] = -rot[r][0]
    return t, quat_from_matrix(rot), tuple(s)


# ------------------------------------------------------------------ glTF


@functools.lru_cache(maxsize=None)
def gltf_doc(rel):
    data = open(os.path.join(ROOT, rel), "rb").read()
    n = struct.unpack("<I", data[12:16])[0]
    return json.loads(data[20 : 20 + n])


def node_matrix(node):
    if "matrix" in node:
        return col_major(node["matrix"])
    return trs_matrix(node.get("translation", (0, 0, 0)), node.get("rotation", (0, 0, 0, 1)), node.get("scale", (1, 1, 1)))


def mesh_nodes(rel, with_path=False):
    """[(node index, name, model-space matrix)] of every visible node with a
    mesh (plus its path of node names and its glTF material names when
    `with_path`)."""
    doc = gltf_doc(rel)
    out = []

    def visit(i, parent, path):
        node = doc["nodes"][i]
        if node.get("extensions", {}).get("KHR_node_visibility", {}).get("visible") is False:
            return
        m = mat_mul(parent, node_matrix(node))
        name = node.get("name", f"node{i}")
        path = path + [name]
        if "mesh" in node:
            if with_path:
                mats = [doc["materials"][p["material"]].get("name") if "material" in p else None
                        for p in doc["meshes"][node["mesh"]]["primitives"]]
                out.append((i, name, m, "/".join(path), mats))
            else:
                out.append((i, name, m))
        for c in node.get("children", []):
            visit(c, m, path)

    for r in doc["scenes"][doc.get("scene", 0)]["nodes"]:
        visit(r, trs_matrix(), [])
    return out


def has_lod_suffix(name):
    """`name` ends in `_LOD<digits>` (case-insensitive)."""
    base, _, suffix = name.rpartition("_")
    return bool(base) and len(suffix) > 3 and suffix[:3].lower() == "lod" and suffix[3:].isdigit()


def generated_lods(rel):
    """{node index: [node index of LOD 1, 2, ...]} of the levels of detail the
    model's import settings generate (empty without `lod_count`).

    Mirrors `ember_renderer::mesh_process`: every node with a mesh that is
    not a hand-made `_LOD<n>` level (nor the base of one) is a source, and
    the generated nodes are appended after the file's nodes level by level,
    so level k of source s is node `len(nodes) + (k - 1) * len(sources) + s`.
    `crates/ember-runtime/tests/tps_demo.rs` checks the result against the
    engine's own layout."""
    settings = os.path.join(ROOT, rel + ".import.ron")
    if not os.path.exists(settings):
        return {}
    m = re.search(r"\blod_count:\s*(\d+)", open(settings).read())
    count = min(int(m.group(1)), 4) if m else 0
    if count == 0:
        return {}
    doc = gltf_doc(rel)
    nodes = doc["nodes"]
    parent = {}
    for i, node in enumerate(nodes):
        for c in node.get("children", []):
            parent[c] = i
    name = lambda i: nodes[i].get("name", "")
    taken = {(parent.get(i), name(i).rpartition("_")[0].lower()) for i in range(len(nodes)) if has_lod_suffix(name(i))}
    sources = [
        i for i, node in enumerate(nodes)
        if "mesh" in node and doc["meshes"][node["mesh"]]["primitives"]
        and not has_lod_suffix(name(i)) and (parent.get(i), name(i).lower()) not in taken
    ]
    return {src: [len(nodes) + (k - 1) * len(sources) + s for k in range(1, count + 1)]
            for s, src in enumerate(sources)}


def triangles(rel, node):
    doc = gltf_doc(rel)
    total = 0
    for prim in doc["meshes"][doc["nodes"][node]["mesh"]]["primitives"]:
        accessor = prim.get("indices", prim["attributes"]["POSITION"])
        total += doc["accessors"][accessor]["count"] // 3
    return total


# ------------------------------------------------------------------ RON


def f(x):
    x = float(x)
    if abs(x) < 1e-9:
        x = 0.0
    return repr(round(x, 6))


def vec(v):
    return "(" + ", ".join(f(c) for c in v) + ")"


def ron_str(s):
    return json.dumps(s)


class Entity:
    def __init__(self, eid, name, parent):
        self.id = eid
        self.name = name
        self.parent = parent
        self.t = (0, 0, 0)
        self.r = (0, 0, 0, 1)
        self.s = (1, 1, 1)
        self.tags = []
        self.parts = {}

    def place(self, m):
        self.t, self.r, self.s = decompose(m)
        return self

    def ron(self):
        lines = [f"      id: {self.id},"]
        if self.name:
            lines.append(f"      name: {ron_str(self.name)},")
        if self.parent is not None:
            lines.append(f"      parent: {self.parent.id},")
        if self.tags:
            lines.append("      tags: [" + ", ".join(ron_str(t) for t in self.tags) + "],")
        lines.append(f"      transform: (translation: {vec(self.t)}, rotation: {vec(self.r)}, scale: {vec(self.s)}),")
        for k, v in self.parts.items():
            lines.append(f"      {k}: {v},")
        return "    (\n" + "\n".join(lines) + "\n    ),\n"


class Doc:
    def __init__(self):
        self.entities = []

    def add(self, name, parent=None):
        e = Entity(len(self.entities) + 1, name, parent)
        self.entities.append(e)
        return e


HEADER = "#![enable(implicit_some)]\n// GENERATED by tools/make_scene.py; edit the generator, not this file.\n"


def write(rel, text):
    path = os.path.join(ROOT, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as fh:
        fh.write(text)
    print(f"wrote {rel}")


def write_prefab(rel, doc):
    body = "".join(e.ron() for e in doc.entities)
    write(rel, HEADER + f"(\n  version: 2,\n  root: 1,\n  entities: [\n{body}  ],\n)\n")


def write_scene(rel, name, settings, doc):
    body = "".join(e.ron() for e in doc.entities)
    write(rel, HEADER + f"(\n  version: 2,\n  name: {ron_str(name)},\n  settings: {settings},\n  entities: [\n{body}  ],\n)\n")


def gltf_mesh(path, node):
    return f'(mesh: Gltf(path: "{path}", node: {node}))'


def data(name):
    return json.load(open(os.path.join(DATA, name + ".json")))


# ------------------------------------------------------------------ level


def settings():
    """level/geometry/environment.tres with menu/settings.gd's defaults
    (shadows, SSAO, bloom, volumetric fog on; no MSAA)."""
    ambient = lin((0.258824, 0.203922, 0.152941))
    fog = lin((0.4, 0.25098, 0.101961))
    return (
        "(\n    gravity: (0.0, -9.8, 0.0),\n    environment: (\n"
        # Godot: tonemap_exposure 4.5 (AgX).
        f"      exposure_ev: {f(math.log2(4.5))},\n"
        "      tonemapping: AgX,\n"
        # Ambient light: a constant colour (ambient_light_source = COLOR),
        # no visible sky (black background at energy 0.4).
        f"      ibl_intensity: {f(AMBIENT)},\n"
        "      sky_intensity: 1.0,\n"
        f"      sky_gradient: (top: {vec(ambient)}, horizon: {vec(ambient)}, curve: 1.0, "
        f"ground_horizon: {vec(ambient)}, ground_bottom: {vec(ambient)}, ground_curve: 1.0, energy: 1.0),\n"
        "      show_skybox: false,\n"
        "      clear_color: (0.0, 0.0, 0.0),\n"
        "      bloom: (enabled: true, threshold: 0.9, intensity: 0.1),\n"
        "      ssao: (enabled: true, radius: 1.0, intensity: 3.0, direct_lighting: 0.59),\n"
        "      shadows: (enabled: true, local_shadows: true, max_local_shadows: 16),\n"
        f"      fog: (enabled: true, mode: Exponential, color: {vec(fog)}, density: {f(FOG_DENSITY)}, sky_amount: 0.0),\n"
        "      grading: (saturation: 1.4),\n"
        f"      volumetric_fog: (enabled: true, density: 0.001),\n"
        "      msaa_samples: 1,\n"
        "      fxaa: false,\n"
        "    ),\n  )"
    )


def level(doc, root):
    lvl = data("level")
    geometry = doc.add("Geometry", root)
    for piece in LEVEL_PIECES:
        path = f"assets/models/{piece}.glb"
        group = doc.add(piece.capitalize(), geometry)
        lods = generated_lods(path)
        for i, name, m, node_path, mats in mesh_nodes(path, with_path=True):
            e = doc.add(name, group).place(m)
            if "light_shafts" in mats:
                e.parts["mesh_renderer"] = (
                    f'(mesh: Gltf(path: "{path}", node: {i}), cast_shadows: false, '
                    'material_asset: "assets/materials/light_shaft.material.ron")'
                )
            elif node_path.endswith("Plasma/MeshInstance3D"):
                e.parts["mesh_renderer"] = (
                    f'(mesh: Gltf(path: "{path}", node: {i}), cast_shadows: false, '
                    'material_asset: "assets/materials/plasma.material.ron")'
                )
                e.parts["script"] = '(path: "scripts/billboard.spk")'
            else:
                e.parts["mesh_renderer"] = gltf_mesh(path, i)
                if i in lods and triangles(path, i) >= LOD_MIN_TRIANGLES:
                    # Each level takes over at half the screen size of the one
                    # before (instantiated models' default). Godot's mesh levels
                    # switch without a cross-fade, and so do these.
                    levels = ", ".join(
                        f'(mesh: Gltf(path: "{path}", node: {n}), screen_size: {f(0.5 ** (k + 1))})'
                        for k, n in enumerate(lods[i]))
                    e.parts["lod"] = f"(levels: [{levels}], fade_time: 0.0)"

    colliders = doc.add("Colliders", root)
    for c in lvl["colliders"]:
        m = col_major(c["global"])
        t, r, s = decompose(m)
        shape = c["shape"]
        e = doc.add(c["path"].rsplit("/", 1)[-1], colliders)
        e.t, e.r = t, r
        layers = f"layers: {c['layer']}, mask: {ember_mask(c['layer'], c['mask'])}"
        if shape["type"] == "box":
            half = tuple(abs(shape["size"][k] * s[k]) / 2 for k in range(3))
            e.parts["collider"] = f"(shape: Box(half_extents: {vec(half)}), {layers})"
        elif shape["type"] == "cylinder":
            e.parts["collider"] = (
                f"(shape: Cylinder(half_height: {f(shape['height'] * abs(s[1]) / 2)}, "
                f"radius: {f(shape['radius'] * max(abs(s[0]), abs(s[2])))}), {layers})"
            )
        elif shape["type"] == "concave":
            e.s = s
            e.parts["collider"] = f"({layers})"
            e.parts["mesh_collider"] = f'(shape: TriMesh(mesh: Gltf(path: "{COLLISION}", node: {shape["mesh"]})))'
        else:
            raise SystemExit(f"unsupported collider {shape['type']} at {c['path']}")
        e.parts["rigid_body"] = "(body_type: Fixed)"

    lights = doc.add("Lights", root)
    for l in lvl["lights"]:
        if not l.get("visible", True):
            continue
        # Godot lights shine along -Z; so do Ember's.
        e = doc.add(l["path"].rsplit("/", 2)[-2], lights).place(col_major(l["global"]))
        e.s = (1, 1, 1)
        color = vec(l["light_color"][:3])
        shadows = "true" if l.get("shadow_enabled") else "false"
        if l["type"] == "SpotLight3D":
            outer = l.get("spot_angle", 45.0)
            e.parts["spot_light"] = (
                f"(color: {color}, intensity: {f(light_intensity(l['light_energy'], l.get('spot_attenuation', 1.0)))}, range: {f(l['spot_range'])}, "
                f"inner_angle: {f(outer * 0.8)}, outer_angle: {f(outer)}, cast_shadows: {shadows})"
            )
        else:
            e.parts["point_light"] = (
                f"(color: {color}, intensity: {f(light_intensity(l['light_energy'], l.get('omni_attenuation', 1.0)))}, range: {f(l['omni_range'])}, "
                f"cast_shadows: {shadows})"
            )

    for k, v in enumerate(lvl["voxel_gi"]):
        e = doc.add("VoxelGI", root).place(col_major(v["global"]))
        e.parts["irradiance_volume"] = (
            f"(size: {vec(v['size'])}, probe_counts: {vec(GI_PROBES).replace('.0', '')}, bounces: 2, resolution: 16, "
            f'blend_distance: 1.0, intensity: {f(GI_INTENSITY)}, data: "scenes/level.irradiance")'
        )

    # The demo hides its reflection probes when VoxelGI provides the indirect
    # light (level.gd, setup_voxelgi: the default GI mode), so they ship
    # inactive here too. On the level's metallic surfaces their captures would
    # replace the dim, GI-scaled sky reflection with the lit room.
    probes = doc.add("ReflectionProbes", root)
    probes.parts["inactive"] = "()"
    for k, p in enumerate(lvl["reflection_probes"]):
        e = doc.add(f"ReflectionProbe{k + 1}", probes).place(col_major(p["global"]))
        e.parts["reflection_probe"] = (
            f"(size: {vec(p['size'])}, box_projection: {'true' if p['box_projection'] else 'false'}, "
            f"intensity: {f(p['intensity'])}, resolution: 128)"
        )

    music = doc.add("Music", root)
    music.parts["audio_source"] = (
        '(path: "assets/sounds/music.ogg", volume: 1.0, looping: true, spatial: false, '
        'play_on_start: true, stream: true)'
    )
    return lvl


def view_camera(doc, root):
    cam = doc.add("ViewCamera", root)
    cam.t = (64.82, 3.0, 84.0)
    cam.parts["camera"] = "(fov_y_degrees: 70.0, near: 0.05, far: 400.0)"
    cam.parts["script"] = '(path: "scripts/view_camera.spk", fields: {"shot_frames": Int(60)})'


def spawn_points(doc, root, lvl):
    """The demo's PlayerSpawnpoints / RobotSpawnpoints markers, tagged for level.spk."""
    for group, key, tag in (("PlayerSpawnpoints", "player_spawns", "player_spawn"),
                            ("RobotSpawnpoints", "robot_spawns", "robot_spawn")):
        g = doc.add(group, root)
        for k, m in enumerate(lvl[key]):
            e = doc.add(f"{tag}{k + 1}", g).place(col_major(m))
            e.tags.append(tag)


def ember_mask(layer, mask):
    """The Ember mask of a Godot collision object on `layer` with `mask`.

    Godot lets two bodies touch when either one's mask has the other's layer
    (and a moving body only needs its own mask); Ember, like rapier, needs
    both. So the level's statics also take the layers of every actor whose
    mask covers them.
    """
    for actor_layers, actor_mask in ((PLAYER_LAYERS, PLAYER_MASK), (ROBOT_LAYERS, ROBOT_MASK)):
        if actor_mask & layer:
            mask |= actor_layers
    return mask


def forklifts(doc, root, lvl):
    """FlyingForklifts: the two forklifts circle the level once every 30 s
    (its AnimationPlayer "mawaru"; spin.spk turns the pivot)."""
    pivot = doc.add("FlyingForklifts", root)
    pivot.parts["script"] = '(path: "scripts/spin.spk")'
    for k, fk in enumerate(lvl["forklifts"]):
        e = doc.add(f"FlyingForklift{k + 1}", pivot).place(col_major(fk["global"]))
        e.parts["prefab_instance"] = '(path: "prefabs/flying_forklift.prefab.ron")'


def level_scene():
    doc = Doc()
    root = doc.add("Level")
    lvl = level(doc, root)
    forklifts(doc, root, lvl)
    view_camera(doc, root)
    write_scene("scenes/view.scene.ron", "TPS Demo (view)", settings(), doc)

    doc = Doc()
    root = doc.add("Level")
    lvl = level(doc, root)
    forklifts(doc, root, lvl)
    spawn_points(doc, root, lvl)
    root.parts["script"] = '(path: "scripts/level.spk")'
    write_scene("scenes/level.scene.ron", "TPS Demo", settings(), doc)

    # The benchmark: the game's level (player, robots) seen by a camera flying
    # through the reference views (bench.spk; lower id, so its camera wins).
    doc = Doc()
    root = doc.add("Level")
    bench = doc.add("Benchmark", root)
    bench.t = (64.8, 1.0, 84.0)
    bench.parts["camera"] = "(fov_y_degrees: 70.0, near: 0.05, far: 400.0, primary: true)"
    bench.parts["script"] = '(path: "scripts/bench.spk")'
    lvl = level(doc, root)
    forklifts(doc, root, lvl)
    spawn_points(doc, root, lvl)
    root.parts["script"] = '(path: "scripts/level.spk")'
    write_scene("scenes/benchmark.scene.ron", "TPS Demo (benchmark)", settings(), doc)


# ------------------------------------------------------------------ prefabs

# Collision layers (ember.project.ron): 1 level, 2 player, 4 player only.
PLAYER_LAYERS = 6
PLAYER_MASK = 7
ROBOT_LAYERS = 3
ROBOT_MASK = 3


def player_prefab():
    """player/player.tscn: the capsule body and the camera rig; player.spk
    spawns the robot model under it."""
    doc = Doc()
    root = doc.add("Player")
    root.tags.append("player")
    root.parts["rigid_body"] = "(body_type: KinematicPosition)"
    root.parts["character_controller"] = (
        "(max_slope_degrees: 45.0, step_height: 0.3, snap_to_ground: 0.2)"
    )
    # CapsuleShape3D: height 2, radius 0.5, centred 1 m up.
    root.parts["collider"] = (
        f"(shape: Capsule(half_height: 0.5, radius: 0.5), offset: (0.0, 1.0, 0.0), "
        f"layers: {PLAYER_LAYERS}, mask: {PLAYER_MASK})"
    )
    root.parts["script"] = '(path: "scripts/player.spk")'
    base = doc.add("CameraBase", root)
    base.t = (0.0, 1.6, 0.0)
    rot = doc.add("CameraRot", base)
    # SpringArm3D: turned to look back at the player (the camera rides its
    # +Z, 2.4 m out) and pitched 20 degrees down: R_y(180) * R_x(-20).
    arm = doc.add("SpringArm", rot)
    arm.r = (0.0, 0.984808, 0.173648, 0.0)
    cam = doc.add("PlayerCamera", arm)
    cam.t = (0.0, 0.0, 2.4)
    cam.parts["camera"] = "(fov_y_degrees: 75.0, near: 0.05, far: 300.0, primary: true)"
    write_prefab("prefabs/player.prefab.ron", doc)


def robot_prefab():
    """enemies/red_robot/red_robot.tscn: the body; robot.spk spawns the model."""
    doc = Doc()
    root = doc.add("RedRobot")
    root.parts["rigid_body"] = "(body_type: KinematicPosition)"
    root.parts["character_controller"] = "(max_slope_degrees: 45.0, step_height: 0.3, snap_to_ground: 0.2)"
    root.parts["collider"] = (
        f"(shape: Sphere(radius: 1.11815), offset: (0.0, 1.11815, -0.02), "
        f"layers: {ROBOT_LAYERS}, mask: {ROBOT_MASK})"
    )
    root.parts["script"] = '(path: "scripts/robot.spk")'
    write_prefab("prefabs/red_robot.prefab.ron", doc)


BULLET_BLUE = (0.125490, 0.627451, 1.0)


def emitter(**kw):
    fields = {
        "play_on_start": "true", "looping": "true", "rate": "0.0", "max_particles": "64",
        "lifetime": "(min: 0.3, max: 0.3)", "speed": "(min: 0.0, max: 0.0)",
        "shape": "Point", "size": "(min: 0.1, max: 0.1)", "color": "(1.0, 1.0, 1.0, 1.0)",
        "gravity": "(0.0, 0.0, 0.0)", "blend": "Additive", "space": "World",
    }
    fields.update(kw)
    return "(" + ", ".join(f"{k}: {v}" for k, v in fields.items()) + ")"


def fade_out():
    return "(keys: [(t: 0.0, color: (1.0, 1.0, 1.0, 1.0)), (t: 1.0, color: (1.0, 1.0, 1.0, 0.0))])"


def bullet_prefab():
    """player/bullet/bullet.tscn: a blue glow with a trail and a light; the
    blast (sparks, smoke, flash) plays when it explodes (bullet.spk)."""
    doc = Doc()
    root = doc.add("Bullet")
    root.parts["script"] = '(path: "scripts/bullet.spk")'
    mesh = doc.add("Mesh", root)
    mesh.s = (0.12, 0.12, 0.12)
    mesh.parts["mesh_renderer"] = (
        f"(mesh: Primitive(Sphere), material: (base_color: (0.0, 0.0, 0.0, 1.0), metallic: 0.0, "
        f"roughness: 1.0, emissive: {vec(tuple(c * 12.0 for c in BULLET_BLUE))}, emissive_strength: 1.0), "
        f"cast_shadows: false)"
    )
    light = doc.add("OmniLight3D", root)
    light.parts["point_light"] = f"(color: {vec(BULLET_BLUE)}, intensity: 1.5, range: 1.5, cast_shadows: false)"
    body = doc.add("BulletBody", root)
    # BulletBody/Trail: 25 particles over 0.3 s left behind in world space.
    body.parts["particle_emitter"] = emitter(
        rate="85.0", lifetime="(min: 0.3, max: 0.3)", size="(min: 0.06, max: 0.2)",
        color=f"({f(BULLET_BLUE[0])}, {f(BULLET_BLUE[1])}, {f(BULLET_BLUE[2])}, 1.0)",
        intensity="6.0", color_over_lifetime=fade_out(),
    )
    blast = doc.add("Blast", root)
    blast.parts["inactive"] = "()"
    sparks = doc.add("BlastSparks", blast)
    sparks.parts["particle_emitter"] = emitter(
        play_on_start="false", looping="false", duration="0.3",
        bursts="[(time: 0.0, count: 10, cycles: 1, interval: 0.0)]",
        lifetime="(min: 0.2, max: 0.3)", speed="(min: 3.0, max: 6.0)",
        shape="Sphere(radius: 0.05, surface: false)", size="(min: 0.03, max: 0.06)",
        color=f"({f(BULLET_BLUE[0])}, {f(BULLET_BLUE[1])}, {f(BULLET_BLUE[2])}, 1.0)",
        intensity="10.0", gravity="(0.0, -4.0, 0.0)", color_over_lifetime=fade_out(),
    )
    flash = doc.add("LightBlast", blast)
    flash.parts["particle_emitter"] = emitter(
        play_on_start="false", looping="false", duration="0.2",
        bursts="[(time: 0.0, count: 1, cycles: 1, interval: 0.0)]",
        lifetime="(min: 0.2, max: 0.2)", size="(min: 0.9, max: 0.9)",
        color=f"({f(BULLET_BLUE[0])}, {f(BULLET_BLUE[1])}, {f(BULLET_BLUE[2])}, 1.0)",
        intensity="8.0", color_over_lifetime=fade_out(),
        size_over_lifetime="(keys: [(t: 0.0, value: 0.3), (t: 1.0, value: 1.0)])",
    )
    smoke = doc.add("Smoke", blast)
    smoke.parts["particle_emitter"] = emitter(
        play_on_start="false", looping="false", duration="0.6", max_particles="64",
        bursts="[(time: 0.0, count: 40, cycles: 1, interval: 0.0)]",
        lifetime="(min: 0.4, max: 0.6)", speed="(min: 0.5, max: 1.5)",
        shape="Sphere(radius: 0.1, surface: false)", size="(min: 0.15, max: 0.35)",
        color="(0.25, 0.25, 0.28, 0.6)", blend="Alpha", drag="2.0",
        color_over_lifetime=fade_out(),
    )
    write_prefab("prefabs/bullet.prefab.ron", doc)


FORKLIFT = "assets/models/forklift.glb"


def forklift_prefab():
    """level/forklift/flying_forklift.tscn: one of three cargo forklifts
    (forklift.spk picks it), four thrusters and a shadowed spot light."""
    gdoc = gltf_doc(FORKLIFT)
    fk = data("forklift")
    doc = Doc()
    root = doc.add("FlyingForklift")
    root.parts["script"] = '(path: "scripts/forklift.spk")'
    root.parts["rigid_body"] = "(body_type: KinematicPosition)"
    box = next(n for n in fk["nodes"] if n["path"] == "Collider")["shape"]["size"]
    root.parts["collider"] = (
        f"(shape: Box(half_extents: {vec(tuple(c / 2 for c in box))}), layers: 1, mask: {ember_mask(1, 1)})"
    )
    by_name = {n.get("name"): i for i, n in enumerate(gdoc["nodes"])}
    model = gdoc["nodes"][by_name["FlyingForkliftModel2"]]
    for v in model["children"]:
        node = gdoc["nodes"][v]
        variant = doc.add(node["name"], root).place(node_matrix(node))
        variant.parts["mesh_renderer"] = gltf_mesh(FORKLIFT, v)
        for c in node.get("children", []):
            part = doc.add(gdoc["nodes"][c]["name"], variant).place(node_matrix(gdoc["nodes"][c]))
            part.parts["mesh_renderer"] = gltf_mesh(FORKLIFT, c)
    # Particles1..4: 20 additive dots per 0.5 s, blown backwards at 3 m/s and
    # rising (gravity +6), growing and fading from blue to violet.
    ramp = [(0.0, (0.043137, 0.458824, 1.0, 1.0)), (0.1, (0.42, 0.874333, 1.0, 0.858824)),
            (0.3, (0.945098, 0.627451, 1.0, 0.411765)), (1.0, (0.12549, 0.25098, 1.0, 0.0))]
    gradient = "(keys: [" + ", ".join(f"(t: {f(t)}, color: {vec(c)})" for t, c in ramp) + "])"
    for n in fk["nodes"]:
        if n.get("type") != "CPUParticles3D":
            continue
        t, _, _ = decompose(col_major(n["local"]))
        e = doc.add(n["path"], root)
        e.t = t
        # The emission axis (+Y) turned to the forklift's back (-Z).
        e.r = (-0.707107, 0.0, 0.0, 0.707107)
        e.parts["particle_emitter"] = emitter(
            rate="40.0", max_particles="32", lifetime="(min: 0.5, max: 0.5)",
            speed="(min: 3.0, max: 3.0)", shape="Cone(angle: 10.0, radius: 0.1)",
            size="(min: 1.0, max: 1.0)", angular_velocity="(min: 0.0, max: 360.0)",
            color="(1.0, 1.0, 1.0, 0.176471)", gravity="(0.0, 6.0, 0.0)",
            texture='"assets/textures/forklift_dot.png"', color_over_lifetime=gradient,
            size_over_lifetime="(keys: [(t: 0.0, value: 0.3), (t: 0.2, value: 0.8), (t: 1.0, value: 1.0)])",
        )
    for n in fk["nodes"]:
        if n.get("type") != "SpotLight3D":
            continue
        p = n["props"]
        e = doc.add(n["path"], root).place(col_major(n["local"]))
        e.parts["spot_light"] = (
            f"(color: {vec(p['light_color'][:3])}, "
            f"intensity: {f(light_intensity(p['light_energy'], p.get('spot_attenuation', 1.0)))}, "
            f"range: {f(p['spot_range'])}, inner_angle: {f(p['spot_angle'] * 0.8)}, "
            f"outer_angle: {f(p['spot_angle'])}, cast_shadows: {'true' if p.get('shadow_enabled') else 'false'})"
        )
    write_prefab("prefabs/flying_forklift.prefab.ron", doc)


def main():
    level_scene()
    player_prefab()
    robot_prefab()
    bullet_prefab()
    forklift_prefab()


if __name__ == "__main__":
    main()
