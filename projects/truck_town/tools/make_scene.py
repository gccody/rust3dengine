#!/usr/bin/env python3
"""Writes the scenes and prefabs of the Truck Town port.

    python3 projects/truck_town/tools/make_scene.py

Run tools/make_assets.py first (it converts the models this script reads).
Everything here is transcribed from Godot's demo (town/town_scene.tscn,
town/lamp/lamp_scene.tscn, vehicles/*.tscn, town/sky_*.tres, project.godot):
node transforms, physics values, lights and the environment. Godot's light
energies are mapped with the factors the Brackeys port calibrated
(projects/brackeys3d/tools/godot_to_ember.py); exposure and ambient light
are calibrated below against Godot frames of this demo.

Outputs:

* scenes/main.scene.ron       the town with the car selection menu
* scenes/benchmark.scene.ron  the town driven by scripts/bench.spk
* prefabs/van.prefab.ron, trailer_truck.prefab.ron, tow_truck.prefab.ron
"""

import json
import math
import os
import struct

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

# Godot energy -> Ember intensity.
SUN_PER_ENERGY = 3.2
OMNI_PER_ENERGY = 3.0
SPOT_PER_ENERGY = 3.0
# Calibrated against Godot 4.7 frames of the same moment (AgX in both): at
# exposure 0 the sunlit road, grass and sky match within a few levels, and
# an image-based light of 0.42 (Godot: half the sky's contribution) gives
# the same shadowed walls.
EXPOSURE_EV = 0.0
IBL = 0.42

TOWN = "assets/models/town.glb"
TOWN_COLLISION = "assets/models/town_collision.glb"
VEHICLES = "assets/models/vehicles.glb"
TREE = "assets/models/tree.glb"
LAMP = "assets/models/lamp.glb"
# Node indices in vehicles.glb.
TRAILER_MESH, CAB_MESH, WHEEL_MESH, TOW_MESH, VAN_MESH = 0, 1, 2, 3, 4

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


def quat_mul(a, b):
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return (
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    )


def axis_angle(axis, angle):
    s = math.sin(angle / 2)
    return (axis[0] * s, axis[1] * s, axis[2] * s, math.cos(angle / 2))


def godot_euler(deg):
    """Quaternion of Godot's rotation_degrees (YXZ order: R = Ry Rx Rz)."""
    x, y, z = (math.radians(d) for d in deg)
    return quat_mul(quat_mul(axis_angle((0, 1, 0), y), axis_angle((1, 0, 0), x)), axis_angle((0, 0, 1), z))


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


def godot_matrix(v):
    """4x4 matrix of a Godot Transform3D(12 numbers: basis rows, origin)."""
    return [[v[0], v[1], v[2], v[9]], [v[3], v[4], v[5], v[10]], [v[6], v[7], v[8], v[11]], [0, 0, 0, 1]]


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


def apply(m, p):
    return tuple(m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3] for i in range(3))


# ------------------------------------------------------------------ glTF


def gltf_nodes(rel):
    data = open(os.path.join(ROOT, rel), "rb").read()
    n = struct.unpack("<I", data[12:16])[0]
    doc = json.loads(data[20 : 20 + n])
    return doc


def node_matrix(node):
    if "matrix" in node:
        v = node["matrix"]  # column major
        return [[v[c * 4 + r] for c in range(4)] for r in range(4)]
    return trs_matrix(node.get("translation", (0, 0, 0)), node.get("rotation", (0, 0, 0, 1)), node.get("scale", (1, 1, 1)))


def mesh_nodes(rel, root_scale=1.0):
    """[(node index, name, model-space matrix)] of every node with a mesh;
    `root_scale` is the Godot importer's (`nodes/root_scale`)."""
    doc = gltf_nodes(rel)
    out = []

    def visit(i, parent):
        node = doc["nodes"][i]
        m = mat_mul(parent, node_matrix(node))
        if "mesh" in node:
            out.append((i, node.get("name", f"node{i}"), m))
        for c in node.get("children", []):
            visit(c, m)

    for r in doc["scenes"][doc.get("scene", 0)]["nodes"]:
        visit(r, trs_matrix(s=(root_scale, root_scale, root_scale)))
    return out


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


def gltf_mesh(path, node, extra=""):
    return f'(mesh: Gltf(path: "{path}", node: {node}){extra})'


# Godot puts every vehicle mesh on render layer 2 and gives the blob shadow
# decals a cull mask without it, so a car's shadow never darkens the car.
# Ember's decal layers do the same: vehicles on layer 2, blob shadows paint
# every layer but 2.
VEHICLE = ", decal_layers: 2"
BLOB_CULL_MASK = 0b11111101


# ------------------------------------------------------------------ vehicles


def box_collider(size, offset, friction):
    half = tuple(c / 2 for c in size)
    return f"(shape: Box(half_extents: {vec(half)}), offset: {vec(offset)}, friction: {f(friction)})"


def wheel(doc, parent, name, pos, radius, traction, steering, stiffness, travel=0.2):
    """A VehicleWheel3D with the demo's tuning and the wheel mesh."""
    w = doc.add(name, parent)
    w.t = pos
    w.parts["vehicle_wheel"] = (
        f"(radius: {f(radius)}, suspension_travel: {f(travel)}, suspension_stiffness: {f(stiffness)}, "
        f"damping_compression: 0.88, friction_slip: 1.0, roll_influence: 0.4, "
        f"traction: {str(traction).lower()}, steering: {str(steering).lower()})"
    )
    m = doc.add("Mesh", w)
    m.parts["mesh_renderer"] = gltf_mesh(VEHICLES, WHEEL_MESH, VEHICLE)
    return w


def smoke(doc, parent):
    """The exhaust CPUParticles3D: 125 smoke quads living 1.25 s, emitted at
    1 m/s along (0, 1, -0.5) with a 45 degree spread, growing from nothing
    and fading out, in world space."""
    e = doc.add("Exhaust", parent)
    e.t = (0.201696, -0.022867, -1.10448)
    # The emission axis is local +Y: tilt it towards -Z.
    e.r = axis_angle((1, 0, 0), -math.atan2(0.5, 1.0))
    grey = srgb(0.462745)
    e.parts["particle_emitter"] = (
        "(rate: 100.0, max_particles: 125, lifetime: (min: 1.25, max: 1.25), speed: (min: 1.0, max: 1.0), "
        "shape: Cone(angle: 45.0, radius: 0.0), size: (min: 1.0, max: 1.0), rotation: (min: 0.0, max: 360.0), "
        f"color: ({f(grey)}, {f(grey)}, {f(grey)}, 0.501961), gravity: (0.0, 0.0, 0.0), drag: 0.05, "
        "size_over_lifetime: (keys: [(t: 0.0, value: 0.0), (t: 1.0, value: 1.0)]), "
        "color_over_lifetime: (keys: [(t: 0.0, color: (1.0, 1.0, 1.0, 1.0)), (t: 1.0, color: (1.0, 1.0, 1.0, 0.0))]), "
        'texture: "assets/textures/particle_smoke.png", blend: Alpha, soft_distance: 0.5, lit: 0.0)'
    )
    return e


def blob_shadow(doc, parent, pos, size):
    """Godot's blob shadow Decal (projecting down its -Y, size (x, depth, z)).
    Ember decals project along -Z: turn the box to face down. The box is
    Godot's; its cull mask keeps the vehicles (decal layer 2) out of it."""
    e = doc.add("BlobShadow", parent)
    e.t = pos
    e.r = axis_angle((1, 0, 0), -math.pi / 2)
    e.parts["decal"] = (
        f"(size: {vec((size[0], size[2], size[1]))}, color: (1.0, 1.0, 1.0, 1.0), "
        'texture: "assets/textures/blob_shadow.png", max_angle: 80.0, depth_fade: 0.4, '
        f"cull_mask: {BLOB_CULL_MASK})"
    )
    return e


def headlights(doc, parent, left, right):
    """Two shadowed SpotLight3Ds, off by day (energy 0), as in the demo."""
    for name, pos in (("HeadlightL", left), ("HeadlightR", right)):
        e = doc.add(name, parent)
        e.t = pos
        # Godot's transform flips Y and Z: the light shines along the car's +Z.
        e.r = (0.0, 1.0, 0.0, 0.0)
        e.tags.append("headlight")
        c = lin((1.0, 0.9411765, 0.8627451))
        e.parts["spot_light"] = (
            f"(color: {vec(c)}, intensity: 0.0, range: 30.0, inner_angle: 30.0, outer_angle: 60.0, cast_shadows: true)"
        )


def sounds(doc, body):
    """Engine loop, impacts and horn on the body (Godot's AudioStreamPlayer3Ds)."""
    body.parts["audio_source"] = (
        '(path: "assets/sounds/engine.wav", volume: 1.0, pitch: 0.05, looping: true, spatial: true, '
        'play_on_start: false, max_distance: 60.0)'
    )


def camera(doc, parent, base, offset_matrix, min_d, max_d, height):
    """The follow camera: a top-level Camera3D placed at CameraBase * its
    transform; scripts/follow_camera.spk keeps it between min and max
    distance at `height` above the body (follow_camera.gd)."""
    e = doc.add("Camera", parent)
    e.place(mat_mul(base, offset_matrix))
    e.parts["camera"] = "(fov_y_degrees: 74.0, near: 0.1, far: 4000.0, primary: true)"
    e.parts["audio_listener"] = "(volume: 1.0)"
    e.parts["script"] = (
        '(path: "scripts/follow_camera.spk", fields: {'
        f'"min_distance": Float({f(min_d)}), "max_distance": Float({f(max_d)}), "height": Float({f(height)})}})'
    )
    return e


BODY_POS = (-0.00169557, 0.222867, -0.0955184)
# Godot's VehicleBody3D weighs 40 kg unless set (the demo's cars do not
# set it), and every body gets the project's default damping of 0.1.
VEHICLE_MASS = 40.0
GODOT_DAMPING = "linear_damping: 0.1, angular_damping: 0.1"
CAMERA_BASE = (0, 1.97449, 0)
BEHIND = godot_matrix([-1, 2.11495e-08, -8.48259e-08, 0, 0.970296, 0.241922, 8.74228e-08, 0.241922, -0.970296, 0, 2.032, -4.394])


def vehicle_body(doc, root, mass, friction, mesh_node, collider_parts, tags=("car",), script=True):
    body = doc.add("Body", root)
    body.t = BODY_POS
    body.tags.extend(tags)
    body.parts["rigid_body"] = (
        f"(body_type: Dynamic, mass: {f(mass)}, center_of_mass: (0.0, 0.0, 0.0), can_sleep: true, {GODOT_DAMPING})"
    )
    body.parts["vehicle"] = "()"
    if script:
        body.parts["script"] = '(path: "scripts/vehicle.spk")'
    m = doc.add("Mesh", body)
    m.parts["mesh_renderer"] = gltf_mesh(VEHICLES, mesh_node, VEHICLE)
    if len(collider_parts) == 1:
        size, offset = collider_parts[0]
        body.parts["collider"] = box_collider(size, offset, friction)
    else:
        for i, (size, offset) in enumerate(collider_parts):
            s = doc.add(f"Shape{i + 1}", body)
            s.parts["collider"] = box_collider(size, offset, friction)
    return body


def van():
    doc = Doc()
    root = doc.add("CarBase")
    body = vehicle_body(doc, root, VEHICLE_MASS, 0.5, VAN_MESH, [((0.954078, 1, 2.32662), (0, 0.588269, 0.0774262))])
    for name, x, z, steer in (("Wheel1", 0.573678, 1.10416, True), ("Wheel2", 0.573678, -0.783403, False),
                              ("Wheel3", -0.573678, 1.10416, True), ("Wheel4", -0.573678, -0.783403, False)):
        wheel(doc, body, name, (x, 0.115169, z), 0.25, True, steer, 40.0, 2.0)
    smoke(doc, body)
    blob_shadow(doc, body, (0, 0, 0.05), (1.6, 4, 3))
    headlights(doc, body, (0.4684496, 0.14529891, 1.390707), (-0.47789067, 0.15275164, 1.3893225))
    sounds(doc, body)
    camera(doc, root, trs_matrix(tuple(a + b for a, b in zip(BODY_POS, CAMERA_BASE))), BEHIND, 4.0, 5.0, 1.25)
    return doc


def trailer_truck():
    doc = Doc()
    root = doc.add("TrailerTruck")
    body = vehicle_body(doc, root, VEHICLE_MASS, 1.0, CAB_MESH, [
        ((1.30832, 1.05289, 0.757141), (-0.000307977, 0.526519, 0.060351)),
        ((1.30832, 0.594339, 0.99649), (-0.000307977, 0.297243, 0.937075)),
        ((1.30832, 0.314981, 0.924881), (-0.000307977, 0.157564, -0.780767)),
    ])
    for name, x, z, steer in (("Wheel1", 0.573678, 1.10416, True), ("Wheel2", 0.573678, -0.783403, False),
                              ("Wheel3", -0.573678, 1.10416, True), ("Wheel4", -0.573678, -0.783403, False)):
        wheel(doc, body, name, (x, 0.000773743, z), 0.23, True, steer, 28.0)
    smoke(doc, body)
    blob_shadow(doc, body, (0.00169557, -0.222867, 0.145518), (1.6, 4, 3))
    headlights(doc, body, (0.47184074, 0.13115557, 1.3826402), (-0.47449952, 0.13860829, 1.3812557))
    sounds(doc, body)
    # The trailer: a VehicleBody3D on four free wheels, hitched with a
    # Generic6DOFJoint3D (pitch +-45 deg, yaw +-70 deg, no roll).
    trailer = doc.add("Trailer", root)
    trailer.t = (-0.00169557, 0.637902, -2.78118)
    trailer.parts["rigid_body"] = (
        f"(body_type: Dynamic, mass: {f(VEHICLE_MASS)}, center_of_mass: (0.0, 0.0, 0.0), can_sleep: true, {GODOT_DAMPING})"
    )
    trailer.parts["vehicle"] = "()"
    hitch = (0, 0.704587, -0.960112)
    local = tuple(h - t for h, t in zip(hitch, trailer.t))
    trailer.parts["joint"] = (
        f"(kind: LimitedBall(x: (-0.785398, 0.785398), y: (-1.22173, 1.22173), z: (0.0, 0.0)), "
        f"target: 2, anchor: {vec(local)})"
    )
    for name, x, z, r, k in (("TWheel1", 0.573678, -1.53277, 0.1, 28.0), ("TWheel2", 0.573678, -0.600809, 0.23, 28.0),
                             ("TWheel3", -0.573678, -1.53277, 0.1, 28.0), ("TWheel4", -0.573678, -0.600809, 0.23, 20.0)):
        wheel(doc, trailer, name, (x, -0.402732, z), r, False, False, k)
    m = doc.add("Mesh", trailer)
    m.parts["mesh_renderer"] = gltf_mesh(VEHICLES, TRAILER_MESH, VEHICLE)
    for i, (size, offset) in enumerate([((1.24025, 1.12246, 4.19928), (-0.00484031, 0.553366, 0.0936975)),
                                        ((1.24025, 0.429309, 1.85267), (-0.00484031, -0.222499, -1.05542))]):
        s = doc.add(f"Shape{i + 1}", trailer)
        s.parts["collider"] = box_collider(size, offset, 1.0)
    blob_shadow(doc, trailer, (0.003, -0.661, -1.05), (1.6, 4, 1.8))
    blob_shadow(doc, trailer, (0.0017, -0.4, 0.17), (1.2, 4, 4.2))
    camera(doc, root, trs_matrix(tuple(a + b for a, b in zip(BODY_POS, CAMERA_BASE))),
           godot_matrix([0.560672, -0.476692, 0.67706, 0, 0.817669, 0.575689, -0.828038, -0.322773, 0.458444,
                         3.17413, 0.914613, 1.8828]), 5.0, 7.0, 2.5)
    assert body.id == 2
    return doc


def tow_truck():
    doc = Doc()
    root = doc.add("TowTruck")
    body = vehicle_body(doc, root, VEHICLE_MASS, 1.0, TOW_MESH, [((1.17624, 0.6963, 2.23996), (0, 0.391365, 0.158069))])
    for name, x, z, steer in (("Wheel1", 0.573678, 1.10416, True), ("Wheel2", 0.573678, -0.783403, False),
                              ("Wheel3", -0.573678, 1.10416, True), ("Wheel4", -0.573678, -0.783403, False)):
        wheel(doc, body, name, (x, 0.000773743, z), 0.18, True, steer, 30.0)
    smoke(doc, body)
    blob_shadow(doc, body, (0.00169557, -0.222867, 0.145518), (1.6, 4, 3))
    headlights(doc, body, (0.47014517, 0.12125607, 1.3797973), (-0.4761951, 0.1287088, 1.3784128))
    sounds(doc, body)
    # The chain: five 1 kg capsules on pin (ball) joints, then the towed van.
    links = [
        ((1, 0, 0, 0, 0.846248, -0.53279, 0, 0.53279, 0.846248), (0, 1.10846, -1.55698)),
        ((1, 0, 0, 0, 0.846248, -0.53279, 0, 0.53279, 0.846248), (0, 0.803378, -1.75806)),
        ((1, 0, 0, 0, 0.846248, -0.53279, 0, 0.53279, 0.846248), (0, 0.490045, -1.96106)),
        ((1, 0, 0, 0, 0.447167, -0.894451, 0, 0.894451, 0.447167), (0, 0.290326, -2.19413)),
        ((1, 0, 0, 0, 0.0993884, -0.995049, 0, 0.995049, 0.0993884), (0, 0.205717, -2.50193)),
    ]
    pins = [(0, 1.28044, -1.4153), (0, 0.962693, -1.6492), (0, 0.644947, -1.85661), (0, 0.350687, -2.04279),
            (0, 0.217609, -2.33375), (0, 0.148269, -2.64894)]
    metal = "material: (base_color: (0.361, 0.361, 0.361, 1.0), metallic: 1.0, roughness: 0.5)"
    previous = body
    for i, (basis, pos) in enumerate(links):
        m = godot_matrix(list(basis) + list(pos))
        link = doc.add(f"ChainB{i + 1}", root).place(m)
        link.parts["rigid_body"] = f"(body_type: Dynamic, mass: 1.0, {GODOT_DAMPING})"
        link.parts["collider"] = "(shape: Capsule(half_height: 0.1, radius: 0.05), friction: 1.0)"
        # Godot's CapsuleMesh (radius 0.05, height 0.42): Ember's unit
        # capsule primitive is 0.5 m in radius and 2 m tall.
        vis = doc.add("Mesh", link)
        vis.s = (0.1, 0.21, 0.1)
        vis.parts["mesh_renderer"] = f"(mesh: Primitive(Capsule), {metal}{VEHICLE})"
        inv = invert_rigid(m)
        link.parts["joint"] = f"(kind: Ball, target: {previous.id}, anchor: {vec(apply(inv, pins[i]))})"
        previous = link
    towed = vehicle_body(doc, root, 10.0, 0.5, VAN_MESH, [((0.954078, 1, 2.32662), (0, 0.588269, 0.0774262))],
                         tags=(), script=False)
    towed.name = "Body2"
    towed.t = (-0.00169557, 0.222867, -3.97518)
    towed.parts["joint"] = (
        f"(kind: Ball, target: {previous.id}, anchor: {vec(tuple(p - t for p, t in zip(pins[5], towed.t)))})"
    )
    for name, x, z, steer in (("Wheel1", 0.573678, 1.10416, True), ("Wheel2", 0.573678, -0.783403, False),
                              ("Wheel3", -0.573678, 1.10416, True), ("Wheel4", -0.573678, -0.783403, False)):
        wheel(doc, towed, name, (x, 0.115169, z), 0.25, True, steer, 40.0, 2.0)
    blob_shadow(doc, towed, (0.00169557, -0.122867, 0.0251799), (1.6, 4, 3))
    camera(doc, root, trs_matrix(tuple(a + b for a, b in zip(BODY_POS, CAMERA_BASE))), BEHIND, 5.0, 7.0, 1.75)
    return doc


def invert_rigid(m):
    """Inverse of a rotation + translation matrix."""
    rt = [[m[c][r] for c in range(3)] for r in range(3)]
    t = [-sum(rt[r][k] * m[k][3] for k in range(3)) for r in range(3)]
    return [rt[r] + [t[r]] for r in range(3)] + [[0, 0, 0, 1]]


# ------------------------------------------------------------------ town

SKIES = {
    # mood: (top, horizon, ground horizon), sRGB as in town/sky_*.tres.
    "day": ((7.123351e-06, 0.6897872, 0.89266914), (0.7263382, 0.9167612, 0.99999994), (0.7254902, 0.91764706, 1.0)),
}
SKY_CURVE = 0.08919012


def settings():
    top, horizon, ground = (lin(c) for c in SKIES["day"])
    fog = lin((0.7254902, 0.91764706, 1.0))
    return (
        "(\n    gravity: (0.0, -9.8, 0.0),\n    environment: (\n"
        f"      exposure_ev: {f(EXPOSURE_EV)},\n"
        "      tonemapping: AgX,\n"
        f"      ibl_intensity: {f(IBL)},\n"
        # The visible sky is drawn at sky_intensity * ibl_intensity: Godot's 1.
        f"      sky_intensity: {f(1.0 / IBL)},\n"
        f"      sky_gradient: (top: {vec(top)}, horizon: {vec(horizon)}, curve: {f(SKY_CURVE)}, "
        f"ground_horizon: {vec(ground)}, ground_bottom: {vec(lin((0.2, 0.169, 0.133)))}, ground_curve: 0.02, energy: 1.0),\n"
        "      show_skybox: true,\n"
        "      bloom: (enabled: false),\n"
        "      ssao: (enabled: false),\n"
        # Godot: one orthogonal split over 80 m, soft (PCF) filtering.
        "      shadows: (enabled: true, cascades: 1, resolution: 4096, max_distance: 80.0, pcf_radius: 1.5, "
        "local_shadows: true, max_local_shadows: 8),\n"
        f"      fog: (enabled: true, mode: Exponential, color: {vec(fog)}, density: 0.0015, sky_amount: 0.0),\n"
        "      msaa_samples: 2,\n"
        "      fxaa: false,\n"
        "    ),\n  )"
    )


def town(doc, root):
    model = doc.add("TownModel", root)
    for i, name, m in mesh_nodes(TOWN):
        e = doc.add(name, model).place(m)
        e.parts["mesh_renderer"] = gltf_mesh(TOWN, i)
    colliders = doc.add("Colliders", root)
    for i, name, m in mesh_nodes(TOWN_COLLISION):
        e = doc.add(name, colliders).place(m)
        e.parts["collider"] = "(friction: 1.0)"
        e.parts["mesh_collider"] = f'(shape: TriMesh(mesh: Gltf(path: "{TOWN_COLLISION}", node: {i})))'
    ground = doc.add("OuterGroundCollider", colliders)
    ground.t = (0, -5, 0)
    ground.parts["collider"] = "(shape: Box(half_extents: (1024.0, 5.0, 1024.0)), friction: 1.0)"

    # Trees (town/tree/scene.gltf instances) with their capsule colliders.
    trees = doc.add("Trees", model)
    # town/tree/scene.gltf.import scales the Sketchfab model (in cm) by 0.01.
    tree_meshes = mesh_nodes(TREE, root_scale=0.01)
    for k, xf in enumerate([
        (0.375, 0, 0, 0, 0.375, 0, 0, 0, 0.375, 5.548664, 9.214607, 21.853706),
        (-0.1781004, 0, 0.27185518, 0, 0.325, 0, -0.27185518, 0, -0.1781004, 22.705954, 8.334187, -12.540859),
        (0.10563323, 0, 0.42713186, 0, 0.44, 0, -0.42713186, 0, 0.10563323, 50.709362, 10.075925, -6.032544),
        (0.41906354, 0, 0.13411105, 0, 0.44, 0, -0.13411105, 0, 0.41906354, -12.516531, 12.71288, -15.442337),
        (0.23812625, 0, -0.17412893, 0, 0.295, 0, 0.17412893, 0, 0.23812625, -20.612381, 3.7711592, 1.7494526),
    ]):
        m = godot_matrix(xf)
        tree = doc.add(f"Tree{k + 1}" if k else "Tree", trees).place(m)
        for i, name, nm in tree_meshes:
            part = doc.add(name, tree).place(nm)
            part.parts["mesh_renderer"] = gltf_mesh(TREE, i)
        capsule(doc, colliders, f"Tree{k + 1}Collider", m, 2.8510952 + 2.774849)

    # Lamps (town/lamp/lamp_scene.tscn): mesh at 0.74 scale, a shadowed
    # omni light hidden by day, a capsule collider.
    lamps = doc.add("Lamps", root)
    lamp_meshes = mesh_nodes(LAMP)
    for k, pos in enumerate([
        (10.826617, 10.281145, 21.406624), (38.36482, 8.762463, 17.41033), (32.877937, 11.294644, -5.150609),
        (16.558727, 9.149303, -7.0745764), (-13.047234, 5.208529, 4.7793546), (-24.494762, 5.208529, 4.762315),
        (-13.80326, 5.208529, 22.523823), (-44.958977, 8.124198, -17.695438), (-46.080837, 8.124197, 0.42528152),
        (46.96642, 11.294643, -7.1991215),
    ]):
        lamp = doc.add(f"Lamp{k + 1}", lamps)
        lamp.t = pos
        mesh = doc.add("Mesh", lamp)
        mesh.s = (0.74, 0.74, 0.74)
        for i, name, nm in lamp_meshes:
            part = doc.add(name, mesh).place(nm)
            part.parts["mesh_renderer"] = gltf_mesh(LAMP, i)
        light = doc.add("Light", lamp)
        light.t = (0, 3.108294, 0)
        light.tags.append("lamp")
        light.parts["point_light"] = (
            f"(color: {vec(lin((1, 0.941176, 0.705882)))}, intensity: {f(2.0 * OMNI_PER_ENERGY)}, range: 15.0, cast_shadows: true)"
        )
        light.parts["inactive"] = "()"
        capsule(doc, colliders, f"Lamp{k + 1}Collider",
                trs_matrix((pos[0], pos[1] + 0.0969038, pos[2]), s=(0.375, 0.375, 0.375)), 2.774849)

    # The day sun: town_scene.gd's set_mood(DAY) rotation and energy.
    sun = doc.add("DirectionalLight3D", root)
    sun.t = (11.0084, 12.3453, -31.3148)
    sun.r = godot_euler((-55, -120, -31))
    sun.parts["directional_light"] = f"(color: (1.0, 1.0, 1.0), intensity: {f(1.45 * SUN_PER_ENERGY)}, cast_shadows: true)"

    ambient = doc.add("AmbientSound", root)
    ambient.parts["audio_source"] = (
        '(path: "assets/sounds/mood_day.ogg", volume: 1.0, looping: true, spatial: false, '
        'play_on_start: true, stream: true)'
    )

    spawn = doc.add("InstancePos", root)
    spawn.t = (35.48, 8.72405, 14.335)
    spawn.r = (0.0, -math.sqrt(0.5), 0.0, math.sqrt(0.5))
    return spawn


def ui_rect(anchor_min, anchor_max, pivot, position, size, extra=""):
    return (
        f"(anchor_min: {vec(anchor_min)}, anchor_max: {vec(anchor_max)}, pivot: {vec(pivot)}, "
        f"position: {vec(position)}, size: {vec(size)}{extra})"
    )


def hud(doc, root):
    """town_scene.tscn's GameUI and CarUI at Godot's 1152x648 base size: the
    controls panel top left, the turbo meter and speedometer bottom right.
    scripts/town.spk updates them."""
    canvas = doc.add("HUD", root)
    canvas.parts["ui_canvas"] = "(reference_resolution: (1152.0, 648.0), match_width_or_height: 1.0)"
    panel = doc.add("ControlsPanel", canvas)
    # GameUI: the Back button (drawn by town.spk) at (24, 24), 20 px above.
    panel.parts["ui_rect"] = ui_rect((0, 0), (0, 0), (0, 0), (24, 75), (190, 30))
    panel.parts["ui_image"] = "(color: (0.1, 0.1, 0.1, 0.6), corner_radius: 3.0)"
    hint = doc.add("ControlsText", panel)
    hint.parts["ui_rect"] = ui_rect((0, 0), (1, 1), (0, 0), (6, 4), (-12, -8))
    hint.parts["ui_text"] = '(text: "F1 - Toggle controls", size: 16.0, color: (1.0, 1.0, 1.0, 0.5), wrap: false)'
    car_ui = doc.add("CarUI", canvas)
    car_ui.parts["ui_rect"] = ui_rect((1, 1), (1, 1), (1, 1), (-24, -24), (404, 68))
    meter = doc.add("Turbometer", car_ui)
    meter.parts["ui_rect"] = ui_rect((0, 0), (0, 0), (0, 0), (0, 0), (260, 68))
    meter.parts["ui_image"] = '(image: "assets/textures/turbometer_background.png")'
    fill = doc.add("TurboFill", meter)
    fill.parts["ui_rect"] = ui_rect((0, 0), (0, 0), (0, 0), (2, 2), (256, 64))
    fill.parts["ui_image"] = '(image: "assets/textures/turbometer.png", fill_method: Horizontal, fill_amount: 1.0)'
    label = doc.add("TurboLabel", meter)
    label.parts["ui_rect"] = ui_rect((0.5, 0.5), (0.5, 0.5), (0.5, 0.5), (10, -4), (102, 42), ", rotation: -6.92")
    label.parts["ui_text"] = (
        '(text: "TURBO", size: 30.0, color: (0.487, 0.487, 0.487, 1.0), align: Center, valign: Middle, '
        "wrap: false, outline_width: 6.0, outline_color: (1.0, 0.467, 0.467, 1.0))"
    )
    speed = doc.add("Speedometer", car_ui)
    speed.parts["ui_rect"] = ui_rect((1, 0.5), (1, 0.5), (1, 0.5), (0, 0), (140, 40))
    speed.parts["ui_image"] = "(color: (0.1, 0.1, 0.1, 0.6), corner_radius: 3.0)"
    text = doc.add("SpeedText", speed)
    text.parts["ui_rect"] = ui_rect((0, 0), (1, 1), (0.5, 0.5), (0, 0), (0, 0))
    text.parts["ui_text"] = '(text: "Speed: 0.0 m/s", size: 16.0, align: Center, valign: Middle, wrap: false)'


def capsule(doc, parent, name, m, height_offset):
    """The CapsuleShape3D (radius 0.5, height 7.2680664) of a tree or lamp at
    `height_offset` above the instance's origin in its local space, as a
    world-space collider (scales baked in)."""
    t, r, s = decompose(m)
    e = doc.add(name, parent)
    e.t = apply(m, (0, height_offset, 0))
    e.r = r
    k = abs(s[1])
    half = (7.2680664 - 1.0) / 2
    e.parts["collider"] = f"(shape: Capsule(half_height: {f(half * k)}, radius: {f(0.5 * abs(s[0]))}), friction: 1.0)"


def main_scene():
    doc = Doc()
    root = doc.add("TownScene")
    root.parts["script"] = '(path: "scripts/town.spk")'
    town(doc, root)
    hud(doc, root)
    write_scene("scenes/main.scene.ron", "Truck Town", settings(), doc)


def benchmark_scene():
    doc = Doc()
    root = doc.add("TownScene")
    root.parts["script"] = '(path: "scripts/bench.spk")'
    town(doc, root)
    hud(doc, root)
    write_scene("scenes/benchmark.scene.ron", "Truck Town Benchmark", settings(), doc)


def main():
    write_prefab("prefabs/van.prefab.ron", van())
    write_prefab("prefabs/trailer_truck.prefab.ron", trailer_truck())
    write_prefab("prefabs/tow_truck.prefab.ron", tow_truck())
    main_scene()
    benchmark_scene()


if __name__ == "__main__":
    main()
