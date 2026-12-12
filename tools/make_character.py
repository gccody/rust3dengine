#!/usr/bin/env python3
"""Generates the Starter Content character: ``content/starter/models/character.glb``.

A beginner who drops a model onto a Player Character wants something that walks,
runs and jumps the moment the game starts. The editor's *Character animation*
template picks a model's clips by name (idle, walk, run, jump, fall) and turns
the model to face where it goes, assuming the model faces +Z. This script builds
such a model from code so the starter library ships one with no third-party
licence:

* a friendly low-poly "toy figure" (about 1.8 m tall, metres, +Y up, feet at
  y = 0, centred on x/z = 0, facing +Z) with flat colours for skin, hair, eyes,
  shirt, belt, trousers and shoes (one glTF primitive per material);
* a glTF skin of 20 joints (Root, Hips, Spine, Chest, Neck, Head and, per side,
  Shoulder, UpperArm, LowerArm, Hand, UpperLeg, LowerLeg, Foot). Every joint
  rests unrotated, so inverse bind matrices are pure translations. Body parts
  are lofted tubes whose rings carry the skin weights: rings around elbows,
  knees, the waist and the neck blend two joints so bending does not tear;
* five looping clips named exactly ``Idle``, ``Walk``, ``Run``, ``Jump`` and
  ``Fall``. Walk and Run are in place (the game moves the character); the Hips
  only bob, and that bob is solved from the pose so a planted foot touches the
  floor and never sinks into it. Every clip's last key equals its first, so all
  of them loop seamlessly (Jump is a holdable "going up" pose with a gentle
  kick, because the Character animation template loops whatever it plays).

Only the Python standard library is used (the vector helpers, error collector
and glb reader come from ``make_starter_content.py`` next to this file). The
output is deterministic: re-running produces a byte-identical file. Run from
anywhere:

    python3 tools/make_character.py

After writing, the script validates its own output (glb structure, accessor
bounds, index ranges, joint indices and weights, unit normals, winding against
normals, watertight outward-facing parts, invertible inverse bind matrices that
match the joints, animation targets, increasing key times, unit quaternions,
seamless loops, feet on the floor) and exits non-zero if anything is off.

The generated model is dedicated to the public domain under CC0 1.0.
"""

import json
import math
import os
import struct
import sys

sys.dont_write_bytecode = True  # keep tools/ free of __pycache__
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import make_starter_content as msc  # noqa: E402  (sibling generator, stdlib only)

from make_starter_content import (  # noqa: E402
    TAU, Problems, read_glb, v_add, v_cross, v_dot, v_len, v_norm, v_scale, v_sub)

OUT = os.path.join(msc.OUT, "models", "character.glb")
NAME = "Character"
MAX_TRIANGLES = 3000
FPS = 30  # key rate of the sampled clips (LINEAR interpolation in between)


# ---------------------------------------------------------------------------
# Skeleton
# ---------------------------------------------------------------------------

# (name, parent, bind-pose world position). Every joint rests unrotated: its local axes
# are the model's (+X the figure's left, +Y up, +Z forward), so a positive rotation about
# X swings a hanging limb backwards and pitches the torso or head forwards.
JOINTS = [("Root", None, (0.0, 0.0, 0.0)),
          ("Hips", "Root", (0.0, 0.96, 0.0)),
          ("Spine", "Hips", (0.0, 1.08, 0.0)),
          ("Chest", "Spine", (0.0, 1.26, 0.0)),
          ("Neck", "Chest", (0.0, 1.49, 0.0)),
          ("Head", "Neck", (0.0, 1.58, 0.0))]
for _s, _x in (("L", 1.0), ("R", -1.0)):
    JOINTS += [(f"Shoulder.{_s}", "Chest", (0.07 * _x, 1.43, 0.0)),
               (f"UpperArm.{_s}", f"Shoulder.{_s}", (0.19 * _x, 1.43, 0.0)),
               (f"LowerArm.{_s}", f"UpperArm.{_s}", (0.21 * _x, 1.16, -0.005)),
               (f"Hand.{_s}", f"LowerArm.{_s}", (0.23 * _x, 0.91, 0.0))]
for _s, _x in (("L", 1.0), ("R", -1.0)):
    JOINTS += [(f"UpperLeg.{_s}", "Hips", (0.095 * _x, 0.91, 0.0)),
               (f"LowerLeg.{_s}", f"UpperLeg.{_s}", (0.095 * _x, 0.50, 0.005)),
               (f"Foot.{_s}", f"LowerLeg.{_s}", (0.095 * _x, 0.09, 0.0))]
JOINT_INDEX = {name: i for i, (name, _, _) in enumerate(JOINTS)}
BIND = {name: pos for name, _, pos in JOINTS}
PARENT = {name: parent for name, parent, _ in JOINTS}


# ---------------------------------------------------------------------------
# Colours (authored in sRGB, stored linear as glTF expects)
# ---------------------------------------------------------------------------


def srgb(hex_rgb):
    def lin(c):
        c /= 255.0
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4

    return tuple(lin(int(hex_rgb[i:i + 2], 16)) for i in (0, 2, 4))


MATERIALS = [  # (name, sRGB colour, roughness)
    ("skin", "f2c29b", 0.7),
    ("hair", "5a3a22", 0.8),
    ("eyes", "1c1c24", 0.35),
    ("shirt", "f0782d", 0.75),
    ("belt", "3b2f2a", 0.6),
    ("trousers", "35508a", 0.85),
    ("shoes", "e9e4dc", 0.6),
]
MAT = {name: i for i, (name, _, _) in enumerate(MATERIALS)}


# ---------------------------------------------------------------------------
# A skinned mesh builder: closed lofted parts with per-ring weights
# ---------------------------------------------------------------------------


class SkinMesh:
    """Triangles grouped by material, every vertex with up to four joint weights."""

    def __init__(self):
        self.prims = [{"pos": [], "nrm": [], "jnt": [], "wgt": [], "idx": []}
                      for _ in MATERIALS]

    def vertex(self, mat, p, n, weights):
        prim = self.prims[mat]
        items = sorted(((w, JOINT_INDEX[j]) for j, w in weights.items() if w > 0.0),
                       key=lambda e: (-e[0], e[1]))[:4]
        total = sum(w for w, _ in items)
        jnt = [j for _, j in items] + [0] * (4 - len(items))
        wgt = [w / total for w, _ in items] + [0.0] * (4 - len(items))
        prim["pos"].append(tuple(p))
        prim["nrm"].append(v_norm(n))
        prim["jnt"].append(tuple(jnt))
        prim["wgt"].append(tuple(wgt))
        return len(prim["pos"]) - 1


def blend(a, b, t):
    """Weights `1 - t` on joint a and `t` on joint b."""
    if t <= 0.0:
        return {a: 1.0}
    if t >= 1.0:
        return {b: 1.0}
    return {a: 1.0 - t, b: t}


class PointRing:
    """A cross-section given point by point (as many points as the loft's segments)."""

    def __init__(self, points, weights, mat=None):
        self.points, self.weights, self.mat = points, weights, mat

    def point(self, angle):
        j = round(angle / TAU * len(self.points)) % len(self.points)
        return self.points[j]


class Ring:
    """One cross-section of a loft: a superellipse in the plane spanned by u and v."""

    def __init__(self, center, ru, rv, weights, u=(1.0, 0.0, 0.0), v=(0.0, 0.0, 1.0),
                 n=2.0, mat=None):
        self.center, self.ru, self.rv, self.weights = center, ru, rv, weights
        self.u, self.v, self.n = u, v, n
        self.mat = mat  # material of the band from this ring to the next (None: the part's)

    def point(self, angle):
        c, s = math.cos(angle), math.sin(angle)
        e = 2.0 / self.n
        c = math.copysign(abs(c) ** e, c)
        s = math.copysign(abs(s) ** e, s)
        return v_add(self.center, v_add(v_scale(self.u, self.ru * c),
                                        v_scale(self.v, self.rv * s)))


def loft(mesh, mat, rings, segments, start, end, phase=0.0):
    """A closed part: rings joined by quads, capped by a fan to a pole at each end.

    `start` and `end` are (pole position, weights). Normals are smooth (area-weighted
    face normals) across the whole part, also where bands change material, and the
    part is oriented outwards by its signed volume."""
    rcount = len(rings)
    pts, wts = [], []
    for ring in rings:
        for j in range(segments):
            pts.append(ring.point(phase + TAU * j / segments))
            wts.append(ring.weights)
    p0, p1 = len(pts), len(pts) + 1
    pts += [start[0], end[0]]
    wts += [start[1], end[1]]

    def g(i, j):
        return i * segments + j % segments

    faces = []  # (a, b, c, band material)
    band_mat = [r.mat if r.mat is not None else mat for r in rings]
    for j in range(segments):
        faces.append((p0, g(0, j), g(0, j + 1), band_mat[0]))
        faces.append((p1, g(rcount - 1, j + 1), g(rcount - 1, j), band_mat[rcount - 1]))
    for i in range(rcount - 1):
        for j in range(segments):
            m = band_mat[i]
            faces.append((g(i, j), g(i + 1, j), g(i + 1, j + 1), m))
            faces.append((g(i, j), g(i + 1, j + 1), g(i, j + 1), m))
    volume = sum(v_dot(pts[a], v_cross(pts[b], pts[c])) for a, b, c, _ in faces)
    if volume < 0.0:
        faces = [(a, c, b, m) for a, b, c, m in faces]
    normals = [(0.0, 0.0, 0.0)] * len(pts)
    for a, b, c, _ in faces:
        n = v_cross(v_sub(pts[b], pts[a]), v_sub(pts[c], pts[a]))
        for k in (a, b, c):
            normals[k] = v_add(normals[k], n)
    emitted = {}
    for a, b, c, m in faces:
        if v_len(v_cross(v_sub(pts[b], pts[a]), v_sub(pts[c], pts[a]))) < 1e-12:
            continue
        idx = []
        for k in (a, b, c):
            if (m, k) not in emitted:
                emitted[(m, k)] = mesh.vertex(m, pts[k], normals[k], wts[k])
            idx.append(emitted[(m, k)])
        mesh.prims[m]["idx"] += idx


def ellipsoid(mesh, mat, center, radii, weights, rings=8, segments=12):
    """An ellipsoid (lofted along +Y) bound to fixed weights."""
    cx, cy, cz = center
    rx, ry, rz = radii
    rs = []
    for k in range(1, rings):
        theta = math.pi * k / rings
        s = math.sin(theta)
        rs.append(Ring((cx, cy - ry * math.cos(theta), cz), rx * s, rz * s, weights))
    loft(mesh, mat, rs, segments, ((cx, cy - ry, cz), weights), ((cx, cy + ry, cz), weights))


# ---------------------------------------------------------------------------
# The figure
# ---------------------------------------------------------------------------

def build_torso(mesh):
    """Pelvis, belly and chest in one tube (trousers, belt, shirt), Hips -> Chest -> Neck."""
    rows = [  # (y, half width, half depth, z offset, weights, band material)
        (0.845, 0.115, 0.085, 0.0, {"Hips": 1.0}, "trousers"),
        (0.88, 0.155, 0.103, 0.0, {"Hips": 1.0}, "trousers"),
        (0.95, 0.168, 0.110, 0.0, {"Hips": 1.0}, "trousers"),
        (1.015, 0.160, 0.106, 0.0, blend("Hips", "Spine", 0.15), "belt"),
        (1.05, 0.156, 0.104, 0.0, blend("Hips", "Spine", 0.4), "shirt"),
        (1.10, 0.150, 0.100, 0.005, blend("Hips", "Spine", 0.75), "shirt"),
        (1.18, 0.158, 0.104, 0.01, {"Spine": 1.0}, "shirt"),
        (1.25, 0.172, 0.112, 0.014, blend("Spine", "Chest", 0.5), "shirt"),
        (1.32, 0.184, 0.118, 0.016, {"Chest": 1.0}, "shirt"),
        (1.39, 0.196, 0.112, 0.012, {"Chest": 1.0}, "shirt"),
        (1.44, 0.186, 0.098, 0.006, {"Chest": 1.0}, "shirt"),
        (1.48, 0.130, 0.074, 0.0, blend("Chest", "Neck", 0.15), "shirt"),
        (1.505, 0.060, 0.050, 0.0, blend("Chest", "Neck", 0.3), "shirt"),
    ]
    rings = [Ring((0.0, y, dz), hw, hd, w, n=2.5, mat=MAT[m]) for y, hw, hd, dz, w, m in rows]
    loft(mesh, MAT["trousers"], rings, 16, ((0.0, 0.83, 0.0), {"Hips": 1.0}),
         ((0.0, 1.512, 0.0), blend("Chest", "Neck", 0.3)))


HEAD_CENTER = (0.0, 1.705, 0.008)
HEAD_RADII = (0.118, 0.138, 0.126)
HEAD_SEGMENTS = 20
HEAD_AZIMUTHS = [TAU * j / HEAD_SEGMENTS for j in range(HEAD_SEGMENTS)]


def head_point(theta, phi, scale):
    """A point of the head's egg: theta from the crown, phi around from the face (+Z)."""
    jaw = 1.0 - 0.12 * max(0.0, -math.cos(theta)) ** 1.5
    s = math.sin(theta) * jaw * scale
    cx, cy, cz = HEAD_CENTER
    rx, ry, rz = HEAD_RADII
    return (cx + rx * s * math.sin(phi), cy + ry * math.cos(theta) * scale,
            cz + rz * s * math.cos(phi))


def hairline(phi):
    """How far down from the crown (radians) the hair reaches at azimuth phi."""
    back = ((1.0 - math.cos(phi)) / 2.0) ** 0.9
    # A fringe swept to the figure's left (+X) over the forehead.
    fringe = 9.0 * math.sin(phi) * ((1.0 + math.cos(phi)) / 2.0) ** 2
    return math.radians(71.0 + 60.0 * back + fringe)


def build_neck_and_head(mesh):
    rows = [(1.45, 0.048, blend("Chest", "Neck", 0.5)), (1.52, 0.047, {"Neck": 1.0}),
            (1.58, 0.046, blend("Neck", "Head", 0.5)), (1.63, 0.045, {"Head": 1.0})]
    rings = [Ring((0.0, y, 0.0), r, r, w) for y, r, w in rows]
    loft(mesh, MAT["skin"], rings, 10, ((0.0, 1.44, 0.0), rows[0][2]),
         ((0.0, 1.64, 0.0), {"Head": 1.0}))
    head = {"Head": 1.0}
    # The head: an egg, slightly narrower at the jaw.
    rs = []
    for k in range(1, 10):
        theta = math.pi * (1.0 - k / 10)
        rs.append(PointRing([head_point(theta, TAU * j / HEAD_SEGMENTS, 1.0)
                             for j in range(HEAD_SEGMENTS)], head))
    loft(mesh, MAT["skin"], rs, HEAD_SEGMENTS, (head_point(math.pi, 0.0, 1.0), head),
         (head_point(0.0, 0.0, 1.0), head))
    # Hair: a cap following the head 5 mm above it down to a hairline that is high over
    # the forehead and low at the back (so the front reads from behind too), then tucked
    # under the skin; the cap is closed by a cone to the head's centre, inside the head.
    rs = []
    for k in range(1, 9):
        rs.append(PointRing([head_point(hairline(phi) * k / 8, phi, 1.045)
                             for phi in HEAD_AZIMUTHS], head))
    rs.append(PointRing([head_point(hairline(phi), phi, 0.96) for phi in HEAD_AZIMUTHS], head))
    loft(mesh, MAT["hair"], rs, HEAD_SEGMENTS, (head_point(0.0, 0.0, 1.045), head),
         (HEAD_CENTER, head))
    for x in (0.042, -0.042):
        ellipsoid(mesh, MAT["eyes"], (x, 1.712, 0.122), (0.015, 0.022, 0.014), head, 4, 8)
    ellipsoid(mesh, MAT["eyes"], (0.0, 1.645, 0.124), (0.022, 0.006, 0.01), head, 3, 8)
    ellipsoid(mesh, MAT["skin"], (0.0, 1.677, 0.134), (0.016, 0.019, 0.016), head, 4, 8)
    for x in (0.118, -0.118):  # ears
        ellipsoid(mesh, MAT["skin"], (x, 1.70, 0.0), (0.016, 0.028, 0.022), head, 4, 8)


def build_arm(mesh, side):
    """Shoulder ball, short sleeve, bare arm and a mitten hand with a thumb."""
    x = 1.0 if side == "L" else -1.0
    sh, ua, la, hd = (f"Shoulder.{side}", f"UpperArm.{side}", f"LowerArm.{side}",
                      f"Hand.{side}")
    (x0, y0, z0), (x1, y1, z1), (x2, y2, z2) = BIND[ua], BIND[la], BIND[hd]

    def at(y):
        """The arm's axis at height y (through shoulder, elbow and wrist)."""
        if y >= y1:
            t = (y0 - y) / (y0 - y1)
            return (x0 + (x1 - x0) * t, y, z0 + (z1 - z0) * t)
        t = (y1 - y) / (y1 - y2)
        return (x1 + (x2 - x1) * t, y, z1 + (z2 - z1) * t)

    rows = [  # (y, radius, weights, band material)
        (1.458, 0.034, blend(sh, ua, 0.6), "shirt"),
        (1.437, 0.052, blend(sh, ua, 0.8), "shirt"),
        (1.39, 0.059, {ua: 1.0}, "shirt"),
        (1.30, 0.058, {ua: 1.0}, "shirt"),
        (1.295, 0.049, {ua: 1.0}, "skin"),
        (1.22, 0.047, {ua: 1.0}, "skin"),
        (1.185, 0.045, blend(ua, la, 0.25), "skin"),
        (1.16, 0.044, blend(ua, la, 0.5), "skin"),
        (1.135, 0.044, blend(ua, la, 0.75), "skin"),
        (1.06, 0.044, {la: 1.0}, "skin"),
        (0.97, 0.036, {la: 1.0}, "skin"),
        (0.925, 0.033, blend(la, hd, 0.5), "skin"),
    ]
    rings = [Ring(at(y), r, r, w, mat=MAT[m]) for y, r, w, m in rows]
    loft(mesh, MAT["shirt"], rings, 10, (at(1.47), blend(sh, ua, 0.6)),
         (at(0.90), {hd: 1.0}))
    # Mitten: flat across the palm (palms face the body), wide front to back.
    hand = {hd: 1.0}
    hx = x2 + 0.004 * x
    rows = [(0.925, 0.025, 0.040, blend(la, hd, 0.7)), (0.885, 0.029, 0.052, hand),
            (0.835, 0.029, 0.054, hand), (0.79, 0.026, 0.048, hand), (0.76, 0.019, 0.036, hand)]
    rings = [Ring((hx, y, z2), ru, rv, w, n=2.4) for y, ru, rv, w in rows]
    loft(mesh, MAT["skin"], rings, 10, ((hx, 0.935, z2), rows[0][3]), ((hx, 0.745, z2), hand))
    ellipsoid(mesh, MAT["skin"], (hx - 0.008 * x, 0.855, z2 + 0.047), (0.014, 0.03, 0.015),
              hand, 4, 8)


def build_leg(mesh, side):
    """Trouser leg from the hip ball to the ankle (knee blended), and a shoe."""
    x = 0.095 if side == "L" else -0.095
    ul, ll, ft = f"UpperLeg.{side}", f"LowerLeg.{side}", f"Foot.{side}"
    rows = [  # (y, radius x, radius z, z offset, weights)
        (0.96, 0.066, 0.070, 0.0, {ul: 1.0}),
        (0.90, 0.080, 0.082, 0.0, {ul: 1.0}),
        (0.78, 0.075, 0.077, 0.004, {ul: 1.0}),
        (0.64, 0.064, 0.066, 0.006, {ul: 1.0}),
        (0.555, 0.057, 0.059, 0.006, blend(ul, ll, 0.25)),
        (0.50, 0.055, 0.057, 0.006, blend(ul, ll, 0.5)),
        (0.445, 0.053, 0.055, 0.003, blend(ul, ll, 0.75)),
        (0.35, 0.054, 0.056, -0.004, {ll: 1.0}),
        (0.22, 0.046, 0.048, -0.002, {ll: 1.0}),
        (0.13, 0.044, 0.046, 0.0, blend(ll, ft, 0.3)),
    ]
    rings = [Ring((x * (1.0 + 0.05 * (y - 0.5)), y, dz), rx, rz, w)
             for y, rx, rz, dz, w in rows]
    loft(mesh, MAT["trousers"], rings, 10, ((x, 0.995, 0.0), {ul: 1.0}),
         ((x, 0.10, 0.0), blend(ll, ft, 0.3)))
    # The shoe: rounded box from heel to toe, flat sole on y = 0.
    foot = {ft: 1.0}
    sx = x * 1.04
    rows = [(-0.072, 0.040, 0.09), (-0.058, 0.054, 0.125), (-0.02, 0.058, 0.135),
            (0.04, 0.059, 0.115), (0.10, 0.060, 0.092), (0.15, 0.055, 0.075),
            (0.18, 0.044, 0.062)]
    # An even segment count turned by half a step puts two vertices at the bottom: centre
    # each ring so they lie on y = 0 and the sole is a flat face.
    n, segments = 3.2, 10
    phase = TAU / (2 * segments)
    low = max(abs(math.sin(phase + TAU * j / segments)) for j in range(segments)) ** (2.0 / n)
    rings = [Ring((sx, h / 2.0 * low, z), hw, h / 2.0, foot, u=(1.0, 0.0, 0.0),
                  v=(0.0, 1.0, 0.0), n=n) for z, hw, h in rows]
    loft(mesh, MAT["shoes"], rings, segments, ((sx, 0.04, -0.078), foot),
         ((sx, 0.028, 0.192), foot), phase=phase)


def build_mesh():
    mesh = SkinMesh()
    build_torso(mesh)
    build_neck_and_head(mesh)
    for side in ("L", "R"):
        build_arm(mesh, side)
        build_leg(mesh, side)
    return mesh


# ---------------------------------------------------------------------------
# Quaternions and forward kinematics
# ---------------------------------------------------------------------------


def q_mul(a, b):
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return (aw * bx + ax * bw + ay * bz - az * by,
            aw * by - ax * bz + ay * bw + az * bx,
            aw * bz + ax * by - ay * bx + az * bw,
            aw * bw - ax * bx - ay * by - az * bz)


def q_axis(axis, degrees):
    h = math.radians(degrees) / 2.0
    s = math.sin(h)
    return (axis[0] * s, axis[1] * s, axis[2] * s, math.cos(h))


def q_rotate(q, v):
    u = (q[0], q[1], q[2])
    t = v_scale(v_cross(u, v), 2.0)
    return v_add(v_add(v, v_scale(t, q[3])), v_cross(u, t))


def euler(rx, ry, rz):
    """Rotation about X first (swing), then Z (spread), then Y (twist), in degrees."""
    q = q_mul(q_axis((0.0, 0.0, 1.0), rz), q_axis((1.0, 0.0, 0.0), rx))
    return q_mul(q_axis((0.0, 1.0, 0.0), ry), q)


def world_pose(rotations, hips_offset):
    """Global (rotation, position) of every joint for local rotations and a Hips offset."""
    out = {}
    for name, parent, pos in JOINTS:
        q = rotations.get(name, (0.0, 0.0, 0.0, 1.0))
        if parent is None:
            out[name] = (q, pos)
            continue
        pq, pp = out[parent]
        local = v_sub(pos, BIND[parent])
        if name == "Hips":
            local = v_add(local, hips_offset)
        out[name] = (q_mul(pq, q), v_add(pp, q_rotate(pq, local)))
    return out


def skin_point(pose, joint, p):
    q, t = pose[joint]
    return v_add(t, q_rotate(q, v_sub(p, BIND[joint])))


def sole_points(side):
    x = BIND[f"Foot.{side}"][0] * 1.04
    return [(x + dx, 0.0, z) for z in (-0.06, -0.02, 0.04, 0.10, 0.16)
            for dx in (-0.035, 0.035)] + [(x, 0.0, 0.185)]


def lowest_sole(pose):
    return min(skin_point(pose, f"Foot.{s}", p)[1] for s in ("L", "R") for p in sole_points(s))


# ---------------------------------------------------------------------------
# Clips: poses as functions of the cycle phase
# ---------------------------------------------------------------------------


def mirror(side, rx, ry, rz):
    return (rx, ry, rz) if side == "L" else (rx, -ry, -rz)


def pose_set(pose, side, joint, rx=0.0, ry=0.0, rz=0.0):
    pose[f"{joint}.{side}"] = mirror(side, rx, ry, rz)


def cyclic(table, f):
    """Periodic Catmull-Rom interpolation of [(phase in [0, 1), values...)] at phase f."""
    f %= 1.0
    n = len(table)
    k = max(i for i in range(n) if table[i][0] <= f) if f >= table[0][0] else n - 1
    p0, p1, p2, p3 = (table[(k + d) % n] for d in (-1, 0, 1, 2))

    def span(a, b):
        return (b[0] - a[0]) % 1.0 or 1.0

    u = ((f - p1[0]) % 1.0) / span(p1, p2)
    # Non-uniform spacing: scale the neighbour slopes to the middle span.
    d1, d2 = span(p0, p1), span(p2, p3)
    m = span(p1, p2)
    out = []
    for i in range(1, len(p1)):
        t1 = (p2[i] - p0[i]) / (d1 + m) * m
        t2 = (p3[i] - p1[i]) / (m + d2) * m
        u2, u3 = u * u, u * u * u
        out.append((2 * u3 - 3 * u2 + 1) * p1[i] + (u3 - 2 * u2 + u) * t1
                   + (-2 * u3 + 3 * u2) * p2[i] + (u3 - u2) * t2)
    return out


# One leg over a gait cycle from its heel strike (phase 0): thigh flexion (forward),
# knee flexion and the foot's pitch in the world (toe down positive), in degrees.
WALK_LEG = [(0.00, 22.0, 3.0, -14.0), (0.10, 19.0, 14.0, 0.0), (0.30, 3.0, 6.0, 0.0),
            (0.50, -14.0, 8.0, 8.0), (0.62, -12.0, 36.0, 32.0), (0.75, 8.0, 62.0, 6.0),
            (0.87, 24.0, 30.0, -6.0), (0.95, 25.0, 6.0, -12.0)]
RUN_LEG = [(0.00, 30.0, 22.0, -4.0), (0.14, 8.0, 40.0, 0.0), (0.30, -22.0, 18.0, 38.0),
           (0.45, -6.0, 88.0, 34.0), (0.60, 40.0, 112.0, 8.0), (0.75, 56.0, 64.0, -6.0),
           (0.90, 40.0, 26.0, -10.0)]


def gait_leg(pose, side, table, f, spread):
    """Poses one leg from a gait table at its own phase f."""
    hip, knee, pitch = cyclic(table, f)
    # The foot's local pitch is its world pitch plus what the thigh and shin turned it.
    pose_set(pose, side, "UpperLeg", -hip, 0.0, spread)
    pose_set(pose, side, "LowerLeg", knee)
    pose_set(pose, side, "Foot", pitch + hip - knee, 0.0, -spread)


def pose_walk(t, period):
    f = t / period  # phase 0: the left heel strikes
    c, c2 = math.cos(TAU * f), math.cos(2.0 * TAU * f)
    pose = {"Hips": (0.0, -5.0 * c, 2.0 * math.sin(2.0 * TAU * f)),
            "Spine": (3.0, 2.0 * c, -1.0 * math.sin(2.0 * TAU * f)),
            "Chest": (1.5 - 1.0 * c2, 6.0 * c, 0.0),
            "Neck": (-1.0, -2.0 * c, 0.0),
            "Head": (-1.0 + 1.0 * c2, -1.0 * c, 0.0)}
    for side, ph in (("L", f), ("R", f + 0.5)):
        gait_leg(pose, side, WALK_LEG, ph, 1.5)
        arm = -20.0 * math.cos(TAU * ph)  # forward swing, opposite to the same side's leg
        pose_set(pose, side, "UpperArm", -arm, 0.0, 6.0)
        pose_set(pose, side, "LowerArm", -(14.0 + 12.0 * max(0.0, arm) / 20.0))
        pose_set(pose, side, "Hand", -4.0, 0.0, 2.0)
        pose_set(pose, side, "Shoulder", -2.0 * math.cos(TAU * ph))
    return pose, 0.0


def pose_run(t, period):
    f = t / period  # phase 0: the left foot lands
    c, c2 = math.cos(TAU * f), math.cos(2.0 * TAU * f)
    pose = {"Hips": (6.0, -9.0 * c, 3.0 * math.sin(2.0 * TAU * f)),
            "Spine": (7.0 + 1.5 * c2, 4.0 * c, -1.5 * math.sin(2.0 * TAU * f)),
            "Chest": (3.0, 11.0 * c, 0.0),
            "Neck": (-5.0, -4.0 * c, 0.0),
            "Head": (-5.0 + 2.0 * c2, -2.0 * c, 0.0)}
    for side, ph in (("L", f), ("R", f + 0.5)):
        gait_leg(pose, side, RUN_LEG, ph, 1.0)
        arm = -36.0 * math.cos(TAU * (ph - 0.04))
        pose_set(pose, side, "UpperArm", -(arm - 4.0), -4.0, 10.0)
        pose_set(pose, side, "LowerArm", -(84.0 + 12.0 * math.cos(TAU * ph)))
        pose_set(pose, side, "Hand", -8.0, 0.0, 4.0)
        pose_set(pose, side, "Shoulder", -4.0 * math.cos(TAU * ph), 0.0, 2.0)
    # Flight: both feet are off the floor after each push-off (phases 0.3-0.5, 0.8-1.0).
    flight = 0.04 * max(0.0, math.sin(TAU * 2.0 * (f - 0.3))) ** 1.2
    return pose, flight


def pose_idle(t, period):
    phi = TAU * t / period
    breath = math.sin(phi)
    # Only the upper body breathes and sways: the legs hold still, so the feet stay put.
    pose = {"Hips": (0.0, 0.0, 0.0),
            "Spine": (0.8 + 0.6 * breath, 0.0, -1.0 * math.sin(phi + 0.4)),
            "Chest": (-1.2 * breath, 1.0 * math.sin(phi + 1.0), 0.4 * math.sin(phi + 0.4)),
            "Neck": (1.0, 0.0, 0.0),
            "Head": (1.5 * math.sin(phi + 2.0), 4.0 * math.sin(phi - 0.5), 0.0)}
    for side in ("L", "R"):
        lift = 1.0 if side == "L" else 0.7
        pose_set(pose, side, "Shoulder", 0.0, 0.0, 1.2 * lift * breath)
        pose_set(pose, side, "UpperArm", -3.0 + 1.5 * breath, -6.0, 2.0 - 1.0 * breath)
        pose_set(pose, side, "LowerArm", -10.0 - 2.0 * breath, 0.0, 0.0)
        pose_set(pose, side, "Hand", -4.0, 0.0, 3.0)
        pose_set(pose, side, "UpperLeg", 0.0, -3.0, 2.0)
        pose_set(pose, side, "LowerLeg", 2.0)
        pose_set(pose, side, "Foot", -2.0, 3.0, -2.0)
    return pose, 0.0


def pose_jump(t, period):
    phi = TAU * t / period
    k = math.sin(phi)
    pose = {"Hips": (-4.0, 0.0, 0.0), "Spine": (-4.0, 0.0, 0.0), "Chest": (-6.0 + 1.0 * k, 0, 0),
            "Neck": (4.0, 0.0, 0.0), "Head": (-6.0, 0.0, 0.0)}
    for side, sign in (("L", 1.0), ("R", -1.0)):
        pose_set(pose, side, "Shoulder", 0.0, 0.0, 8.0)
        # Raised past the horizontal, a negative spread opens the arms outwards.
        pose_set(pose, side, "UpperArm", -150.0 + 4.0 * k, 0.0, -20.0 - 3.0 * k)
        pose_set(pose, side, "LowerArm", -28.0 - 4.0 * k)
        pose_set(pose, side, "Hand", -10.0)
        lead = 1.0 if side == "L" else 0.0
        pose_set(pose, side, "UpperLeg", -(28.0 + 30.0 * lead + 5.0 * sign * k), 0.0, 4.0)
        pose_set(pose, side, "LowerLeg", 55.0 + 35.0 * lead - 6.0 * sign * k)
        pose_set(pose, side, "Foot", 18.0 - 6.0 * lead, 0.0, -4.0)
    return pose, 0.0


def pose_fall(t, period):
    phi = TAU * t / period
    s, c = math.sin(phi), math.cos(phi)
    pose = {"Hips": (0.0, 0.0, 1.5 * s), "Spine": (-5.0, 0.0, -1.5 * s),
            "Chest": (-4.0 + 1.0 * c, 2.0 * s, 0.0), "Neck": (6.0, 0.0, 0.0),
            "Head": (10.0, -3.0 * s, 0.0)}
    for side in ("L", "R"):
        flap = math.sin(phi + (0.0 if side == "L" else 0.7))
        pose_set(pose, side, "Shoulder", 0.0, 0.0, 6.0 + 3.0 * flap)
        pose_set(pose, side, "UpperArm", -10.0 + 6.0 * flap, -4.0, 80.0 + 12.0 * flap)
        pose_set(pose, side, "LowerArm", -20.0 - 10.0 * flap, 0.0, 0.0)
        pose_set(pose, side, "Hand", -6.0, 0.0, 10.0 + 6.0 * flap)
        legs = phi + (0.0 if side == "L" else math.pi)  # the legs pedal in turn
        kick = math.sin(legs)
        pose_set(pose, side, "UpperLeg", -(14.0 + 14.0 * kick), 0.0, 7.0)
        pose_set(pose, side, "LowerLeg", 32.0 + 18.0 * math.sin(legs + 0.9))
        pose_set(pose, side, "Foot", 16.0 + 6.0 * kick, 0.0, -4.0)
    return pose, 0.0


# name -> (pose function, duration in seconds, keys, how the Hips height is found)
#   "ground": the lowest sole point touches the floor (plus the pose's lift, if any)
#   "air": the pose's own lift, raised only if a pointed toe would reach under the floor
CLIPS = [("Idle", pose_idle, 2.4, "ground"), ("Walk", pose_walk, 1.0, "ground"),
         ("Run", pose_run, 0.7, "ground"), ("Jump", pose_jump, 0.5, "air"),
         ("Fall", pose_fall, 1.0, "air")]


def sample_clip(fn, period, mode):
    """Keys at FPS over one period; the last key is the first one again (seamless loop)."""
    count = max(2, round(period * FPS))
    keys = []
    for k in range(count):
        t = period * k / count
        euler_pose, lift = fn(t, period)
        rotations = {name: euler(*e) for name, e in euler_pose.items()}
        low = lowest_sole(world_pose(rotations, (0.0, 0.0, 0.0)))
        if mode == "ground":
            offset = (0.0, -low + lift, 0.0)
        else:  # in the air the pose stays put, but no toe dips below the feet's rest
            offset = (0.0, max(0.0, -low) + lift, 0.0)
        keys.append((rotations, offset))
    keys.append(keys[0])
    times = [period * k / count for k in range(count)] + [period]
    return times, keys


# ---------------------------------------------------------------------------
# glb writer
# ---------------------------------------------------------------------------


def mat4_translation(t):
    m = [1.0, 0, 0, 0, 0, 1.0, 0, 0, 0, 0, 1.0, 0, t[0], t[1], t[2], 1.0]
    return [float(v) for v in m]


def f32(v):
    return struct.unpack("<f", struct.pack("<f", v))[0]


def glb_bytes(mesh):
    binary = bytearray()
    views, accessors = [], []

    def add_view(data, target=None):
        while len(binary) % 4:
            binary.append(0)
        view = {"buffer": 0, "byteOffset": len(binary), "byteLength": len(data)}
        if target is not None:
            view["target"] = target
        views.append(view)
        binary.extend(data)
        return len(views) - 1

    def add_accessor(view, ctype, count, kind, **extra):
        acc = {"bufferView": view, "componentType": ctype, "count": count, "type": kind}
        acc.update(extra)
        accessors.append(acc)
        return len(accessors) - 1

    primitives = []
    for mat, prim in enumerate(mesh.prims):
        if not prim["idx"]:
            continue
        pos32 = [tuple(f32(c) for c in p) for p in prim["pos"]]
        count = len(pos32)
        attrs = {}
        view = add_view(b"".join(struct.pack("<3f", *p) for p in pos32), 34962)
        attrs["POSITION"] = add_accessor(
            view, 5126, count, "VEC3", min=[min(p[k] for p in pos32) for k in range(3)],
            max=[max(p[k] for p in pos32) for k in range(3)])
        view = add_view(b"".join(struct.pack("<3f", *n) for n in prim["nrm"]), 34962)
        attrs["NORMAL"] = add_accessor(view, 5126, count, "VEC3")
        uvs = [msc.box_uv(p, n) for p, n in zip(prim["pos"], prim["nrm"])]
        view = add_view(b"".join(struct.pack("<2f", *uv) for uv in uvs), 34962)
        attrs["TEXCOORD_0"] = add_accessor(view, 5126, count, "VEC2")
        view = add_view(b"".join(struct.pack("<4B", *j) for j in prim["jnt"]), 34962)
        attrs["JOINTS_0"] = add_accessor(view, 5121, count, "VEC4")
        view = add_view(b"".join(struct.pack("<4f", *w) for w in prim["wgt"]), 34962)
        attrs["WEIGHTS_0"] = add_accessor(view, 5126, count, "VEC4")
        view = add_view(struct.pack(f"<{len(prim['idx'])}H", *prim["idx"]), 34963)
        indices = add_accessor(view, 5123, len(prim["idx"]), "SCALAR")
        primitives.append({"attributes": attrs, "indices": indices, "material": mat,
                           "mode": 4})

    ibm = b"".join(struct.pack("<16f", *mat4_translation(v_scale(pos, -1.0)))
                   for _, _, pos in JOINTS)
    ibm_acc = add_accessor(add_view(ibm), 5126, len(JOINTS), "MAT4")

    # Nodes: 0 the model root, 1.. the joints (in JOINTS order), last the skinned mesh.
    joint_node = {name: 1 + i for i, (name, _, _) in enumerate(JOINTS)}
    mesh_node = 1 + len(JOINTS)
    nodes = [{"name": NAME, "children": [joint_node["Root"], mesh_node]}]
    for name, parent, pos in JOINTS:
        node = {"name": name}
        local = pos if parent is None else v_sub(pos, BIND[parent])
        if any(abs(c) > 0.0 for c in local):
            node["translation"] = [f32(c) for c in local]
        children = [joint_node[n] for n, p, _ in JOINTS if p == name]
        if children:
            node["children"] = children
        nodes.append(node)
    nodes.append({"name": f"{NAME}Mesh", "mesh": 0, "skin": 0})

    animations = []
    for clip_name, fn, period, mode in CLIPS:
        times, keys = sample_clip(fn, period, mode)
        tview = add_view(struct.pack(f"<{len(times)}f", *times))
        tacc = add_accessor(tview, 5126, len(times), "SCALAR", min=[f32(times[0])],
                            max=[f32(times[-1])])
        samplers, channels = [], []
        for name, _, _ in JOINTS:
            if name == "Root":
                continue
            quats, prev = [], None
            for rotations, _ in keys:
                q = rotations.get(name, (0.0, 0.0, 0.0, 1.0))
                length = math.sqrt(sum(c * c for c in q))
                q = tuple(c / length for c in q)
                if prev is not None and sum(a * b for a, b in zip(q, prev)) < 0.0:
                    q = tuple(-c for c in q)  # stay on one hemisphere for LINEAR keys
                quats.append(q)
                prev = q
            view = add_view(b"".join(struct.pack("<4f", *q) for q in quats))
            samplers.append({"input": tacc, "interpolation": "LINEAR",
                             "output": add_accessor(view, 5126, len(quats), "VEC4")})
            channels.append({"sampler": len(samplers) - 1,
                             "target": {"node": joint_node[name], "path": "rotation"}})
        hips_rest = v_sub(BIND["Hips"], BIND["Root"])
        moves = [v_add(hips_rest, off) for _, off in keys]
        view = add_view(b"".join(struct.pack("<3f", *m) for m in moves))
        samplers.append({"input": tacc, "interpolation": "LINEAR",
                         "output": add_accessor(view, 5126, len(moves), "VEC3")})
        channels.append({"sampler": len(samplers) - 1,
                         "target": {"node": joint_node["Hips"], "path": "translation"}})
        animations.append({"name": clip_name, "channels": channels, "samplers": samplers})
    while len(binary) % 4:
        binary.append(0)

    materials = []
    for name, hex_rgb, roughness in MATERIALS:
        materials.append({"name": name, "pbrMetallicRoughness": {
            "baseColorFactor": [msc.r4(c) for c in srgb(hex_rgb)] + [1.0],
            "metallicFactor": 0.0, "roughnessFactor": roughness}})
    doc = {
        "asset": {"version": "2.0", "generator": "Ember tools/make_character.py (CC0 1.0)"},
        "scene": 0,
        "scenes": [{"name": NAME, "nodes": [0]}],
        "nodes": nodes,
        "meshes": [{"name": f"{NAME}Mesh", "primitives": primitives}],
        "skins": [{"name": "Skeleton", "skeleton": joint_node["Root"],
                   "joints": [joint_node[n] for n, _, _ in JOINTS],
                   "inverseBindMatrices": ibm_acc}],
        "animations": animations,
        "materials": materials,
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": len(binary)}],
    }
    js = json.dumps(doc, separators=(",", ":")).encode("utf-8")
    while len(js) % 4:
        js += b" "
    total = 12 + 8 + len(js) + 8 + len(binary)
    return (struct.pack("<4sII", b"glTF", 2, total)
            + struct.pack("<I4s", len(js), b"JSON") + js
            + struct.pack("<I4s", len(binary), b"BIN\x00") + bytes(binary))


# ---------------------------------------------------------------------------
# Validation of the written file
# ---------------------------------------------------------------------------

COMPONENTS = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4, "MAT4": 16}
CTYPES = {5121: "B", 5123: "H", 5125: "I", 5126: "f"}


def read_accessor(doc, binary, index, problems, tag):
    acc = doc["accessors"][index]
    view = doc["bufferViews"][acc["bufferView"]]
    comps = COMPONENTS[acc["type"]]
    fmt_char = CTYPES[acc["componentType"]]
    size = struct.calcsize(fmt_char) * comps
    start = view["byteOffset"] + acc.get("byteOffset", 0)
    problems.check(start % 4 == 0, f"{tag}: accessor {index} misaligned")
    problems.check(acc["count"] * size <= view["byteLength"], f"{tag}: accessor {index} "
                   "overruns its view")
    problems.check(view["byteOffset"] + view["byteLength"] <= len(binary),
                   f"{tag}: view {acc['bufferView']} overruns the buffer")
    vals = struct.unpack_from(f"<{acc['count'] * comps}{fmt_char}", binary, start)
    if comps == 1:
        return list(vals), acc
    return [vals[i:i + comps] for i in range(0, len(vals), comps)], acc


def mat4_mul(a, b):
    """Column-major 4x4 product a * b."""
    return [sum(a[r + 4 * k] * b[k + 4 * c] for k in range(4)) for c in range(4)
            for r in range(4)]


def mat4_det(m):
    rows = [[m[r + 4 * c] for c in range(4)] for r in range(4)]

    def det(a):
        if len(a) == 1:
            return a[0][0]
        return sum((-1) ** c * a[0][c] * det([row[:c] + row[c + 1:] for row in a[1:]])
                   for c in range(len(a)))

    return det(rows)


def validate(data, problems):
    doc, binary = read_glb(data)
    nodes = doc["nodes"]
    problems.check(doc["scenes"][0]["nodes"] == [0] and nodes[0]["name"] == NAME,
                   "one scene root node named after the model")
    parent_of = {}
    for i, node in enumerate(nodes):
        for c in node.get("children", []):
            problems.check(0 <= c < len(nodes) and c not in parent_of, f"node {i}: child {c}")
            parent_of[c] = i
    skin = doc["skins"][0]
    joints = skin["joints"]
    problems.check(len(joints) == len(JOINTS) and len(set(joints)) == len(joints),
                   "skin joints")
    problems.check(all(0 < j < len(nodes) for j in joints), "skin joint node indices")

    def world_translation(n):
        t = (0.0, 0.0, 0.0)
        while n is not None:
            problems.check("rotation" not in nodes[n] and "scale" not in nodes[n],
                           f"node {n}: bind pose must be unrotated and unscaled")
            t = v_add(t, tuple(nodes[n].get("translation", (0.0, 0.0, 0.0))))
            n = parent_of.get(n)
        return t

    ibms, _ = read_accessor(doc, binary, skin["inverseBindMatrices"], problems, "skin")
    for k, (j, m) in enumerate(zip(joints, ibms)):
        problems.check(all(math.isfinite(c) for c in m) and abs(mat4_det(m)) > 1e-6,
                       f"inverse bind matrix {k} not invertible")
        bind = mat4_translation(world_translation(j))
        ident = mat4_mul(m, bind)
        problems.check(all(abs(ident[i] - (1.0 if i % 5 == 0 else 0.0)) < 1e-5
                           for i in range(16)), f"inverse bind matrix {k} does not undo "
                       f"joint {nodes[j]['name']}")
    skinned = [i for i, n in enumerate(nodes) if "skin" in n]
    problems.check(len(skinned) == 1 and nodes[skinned[0]].get("mesh") == 0,
                   "the mesh node references the skin")

    tris = 0
    edges = {}
    for p_i, prim in enumerate(doc["meshes"][0]["primitives"]):
        tag = f"primitive {p_i}"
        a = prim["attributes"]
        pos, pacc = read_accessor(doc, binary, a["POSITION"], problems, tag)
        nrm, _ = read_accessor(doc, binary, a["NORMAL"], problems, tag)
        uv, _ = read_accessor(doc, binary, a["TEXCOORD_0"], problems, tag)
        jnt, jacc = read_accessor(doc, binary, a["JOINTS_0"], problems, tag)
        wgt, _ = read_accessor(doc, binary, a["WEIGHTS_0"], problems, tag)
        idx, _ = read_accessor(doc, binary, prim["indices"], problems, tag)
        problems.check(jacc["componentType"] in (5121, 5123), f"{tag}: JOINTS_0 type")
        problems.check(len(pos) == len(nrm) == len(uv) == len(jnt) == len(wgt),
                       f"{tag}: attribute counts differ")
        problems.check(len(idx) % 3 == 0 and idx, f"{tag}: index count")
        problems.check(all(0 <= i < len(pos) for i in idx), f"{tag}: index out of range")
        problems.check(all(j < len(joints) for js in jnt for j in js),
                       f"{tag}: joint index >= joint count")
        problems.check(all(abs(sum(w) - 1.0) < 1e-5 and min(w) >= 0.0 for w in wgt),
                       f"{tag}: weights do not sum to 1")
        for k in range(3):
            problems.check(pacc["min"][k] == min(p[k] for p in pos)
                           and pacc["max"][k] == max(p[k] for p in pos), f"{tag}: min/max")
        problems.check(all(abs(v_len(n) - 1.0) < 1e-3 for n in nrm), f"{tag}: normal length")
        problems.check(all(math.isfinite(c) for p in pos + nrm + uv + wgt for c in p),
                       f"{tag}: non-finite data")
        bad = 0
        for t in range(0, len(idx), 3):
            ia, ib, ic = idx[t], idx[t + 1], idx[t + 2]
            cross = v_cross(v_sub(pos[ib], pos[ia]), v_sub(pos[ic], pos[ia]))
            if v_dot(cross, v_add(v_add(nrm[ia], nrm[ib]), nrm[ic])) <= 0:
                bad += 1
            keys = [tuple(round(c, 5) for c in pos[i]) for i in (ia, ib, ic)]
            for e in ((keys[0], keys[1]), (keys[1], keys[2]), (keys[2], keys[0])):
                edges[e] = edges.get(e, 0) + 1
        problems.check(bad == 0, f"{tag}: {bad} triangles wound against normals")
        tris += len(idx) // 3
    open_edges = sum(1 for (u, w), cnt in edges.items() if edges.get((w, u), 0) != cnt)
    problems.check(open_edges == 0, f"{open_edges} unmatched edges (parts not watertight)")
    problems.check(tris <= MAX_TRIANGLES, f"{tris} triangles (limit {MAX_TRIANGLES})")
    lo, hi = bounds_of(doc, binary, problems)
    problems.check(abs(lo[1]) < 1e-6 and 1.75 < hi[1] < 1.85, f"height {lo[1]}..{hi[1]}")
    problems.check(abs(lo[0] + hi[0]) < 1e-3, "not centred on x")

    names = [a["name"] for a in doc["animations"]]
    problems.check(names == [c[0] for c in CLIPS], f"clip names {names}")
    durations = {}
    for anim in doc["animations"]:
        tag = f"clip {anim['name']}"
        targets = set()
        for ch in anim["channels"]:
            problems.check(0 <= ch["sampler"] < len(anim["samplers"]), f"{tag}: sampler")
            tgt = ch["target"]
            problems.check(tgt["node"] in joints, f"{tag}: channel targets a non-joint")
            problems.check(tgt["path"] in ("rotation", "translation"), f"{tag}: path")
            problems.check((tgt["node"], tgt["path"]) not in targets, f"{tag}: duplicate")
            targets.add((tgt["node"], tgt["path"]))
            problems.check(tgt["path"] == "rotation" or nodes[tgt["node"]]["name"] == "Hips",
                           f"{tag}: translation only on Hips")
            sampler = anim["samplers"][ch["sampler"]]
            times, tacc = read_accessor(doc, binary, sampler["input"], problems, tag)
            out, oacc = read_accessor(doc, binary, sampler["output"], problems, tag)
            problems.check(sampler["interpolation"] == "LINEAR", f"{tag}: interpolation")
            problems.check(len(times) == len(out) >= 2, f"{tag}: key counts")
            problems.check(times[0] == 0.0 and all(b > a for a, b in zip(times, times[1:])),
                           f"{tag}: key times not increasing from 0")
            problems.check(tacc["min"] == [times[0]] and tacc["max"] == [times[-1]],
                           f"{tag}: time min/max")
            problems.check(out[0] == out[-1], f"{tag}: loop not seamless "
                           f"({nodes[tgt['node']]['name']} {tgt['path']})")
            if tgt["path"] == "rotation":
                problems.check(oacc["type"] == "VEC4" and all(
                    abs(math.sqrt(sum(c * c for c in q)) - 1.0) < 1e-5 for q in out),
                    f"{tag}: quaternions not normalised")
            problems.check(all(math.isfinite(c) for v in out for c in v), f"{tag}: non-finite")
            durations[anim["name"]] = times[-1]
        problems.check(len(targets) == len(JOINTS), f"{tag}: every joint but Root rotates, "
                       "Hips also moves")
    # The feet stay on (never under) the floor in the grounded clips.
    for name, fn, period, mode in CLIPS:
        times, keys = sample_clip(fn, period, mode)
        lows = [lowest_sole(world_pose(rot, off)) for rot, off in keys]
        problems.check(min(lows) > -1e-6, f"{name}: a foot goes under the floor")
        if name == "Idle":
            for side in ("L", "R"):
                soles = [[skin_point(world_pose(rot, off), f"Foot.{side}", p)
                          for p in sole_points(side)] for rot, off in keys]
                drift = max(v_len(v_sub(a, b)) for frame in soles
                            for a, b in zip(frame, soles[0]))
                problems.check(drift < 1e-4, f"Idle: foot {side} slides {drift:.4f} m")
        if mode == "ground" and name != "Run":
            problems.check(max(lows) < 1e-6, f"{name}: both feet leave the floor")
    return tris, durations


def bounds_of(doc, binary, problems):
    lo, hi = [math.inf] * 3, [-math.inf] * 3
    for prim in doc["meshes"][0]["primitives"]:
        acc = doc["accessors"][prim["attributes"]["POSITION"]]
        for k in range(3):
            lo[k] = min(lo[k], acc["min"][k])
            hi[k] = max(hi[k], acc["max"][k])
    return lo, hi


def main():
    mesh = build_mesh()
    data = glb_bytes(mesh)
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "wb") as f:
        f.write(data)
    problems = Problems()
    with open(OUT, "rb") as f:
        tris, durations = validate(f.read(), problems)
    problems.check(len(data) < 400_000, f"{len(data)} bytes")
    if problems.items:
        for p in problems.items:
            sys.stderr.write(f"error: {p}\n")
        sys.exit(1)
    clips = ", ".join(f"{n} {d:.2f} s" for n, d in durations.items())
    rel = os.path.relpath(OUT, msc.ROOT)
    sys.stdout.write(f"wrote {rel} ({len(data) / 1e3:.1f} kB, {tris} triangles, "
                     f"{len(JOINTS)} joints; {clips}), all checks passed\n")


if __name__ == "__main__":
    main()
