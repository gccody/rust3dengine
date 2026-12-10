#!/usr/bin/env python3
"""Converts the assets of Godot's TPS demo for the Ember port.

    python3 projects/tps_demo/tools/make_assets.py <godot-4.7-binary> <tps-demo checkout>
    python3 projects/tps_demo/tools/make_assets.py --raw <dir of a previous Godot export> [<tps-demo>]

The demo's models only make sense after Godot has imported them (external
materials, texture settings, collision scenes built around the meshes), so
Godot itself exports them first (tools/godot/export.gd, headless): one glTF
per scene with the materials it renders and one JSON dump of every node. This
script then writes into projects/tps_demo/:

* assets/models/<piece>.glb   the level pieces (core, structure, props,
                              light fixtures), the player, the red robot and
                              its parts, the bullet and the flying forklift,
                              without Godot's physics extensions; textures
                              are external files;
* assets/models/collision.glb one mesh per distinct trimesh collider of the
                              level (TriMesh mesh colliders);
* assets/textures/            every texture once (the pieces share many),
                              at most 1024x1024: JPEG, or PNG where a
                              blended or alpha-tested material needs alpha;
* assets/models/<piece>.glb.import.ron
                              import settings of the level pieces that
                              generate levels of detail (Godot's importer
                              does by default, see LOD_MODELS);
* tools/data/*.json           what glTF cannot carry and the scene generator
                              needs: colliders, lights, spawn points,
                              reflection probes, particle emitters, the
                              player's and robot's rigs (bone attachments,
                              capsule, camera) and the animation graphs.

The textures are downsized from up to 4096x4096 (Godot keeps them in
VRAM-compressed form; Ember uploads RGBA8), which keeps the GPU memory of
both engines comparable and the repository small.
"""

import hashlib
import io
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile

from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
PROJECT = os.path.dirname(HERE)
ASSETS = os.path.join(PROJECT, "assets")
DATA = os.path.join(HERE, "data")
MAX_TEXTURE = 1024

# Level pieces whose meshes get generated levels of detail, as Godot's
# importer gives every mesh (`meshes/generate_lods`, on by default), and are
# reordered for the GPU's vertex cache (Godot's importer does that too).
# tools/make_scene.py reads the settings files back and gives the level's
# larger meshes a `lod` component that uses them. Two levels: the meshes are
# hard-edged (2.8 vertices per triangle), and the simplifier, which keeps
# normal seams, stops at about 40% of the triangles (LOD 1 keeps 52%, LOD 2
# 39%, a third and fourth level would be LOD 2 again). The light fixtures
# are a few dozen triangles each.
LOD_MODELS = ["core", "structure", "props"]
LOD_SETTINGS = "(optimize: true, lod_count: 2, lod_reduction: 0.5)\n"

MODELS = [
    "core",
    "structure",
    "props",
    "lights",
    "player",
    "red_robot",
    "part_head",
    "part_shield",
    "ray",
    "bullet",
    "forklift",
]

# Textures of Godot shader materials (glTF export drops them), for the
# custom shaders in shaders/.
EXTRA_TEXTURES = {
    "level/textures/structure/light_shafts.png": "light_shafts.png",
    "level/textures/structure/Core/core_inner_noise.png": "core_inner_noise.jpg",
    "level/textures/structure/Core/core_inner_noise2.png": "core_inner_noise2.jpg",
    "player/crosshair.png": "crosshair.png",
    "level/forklift/dot.png": "forklift_dot.png",
}

SOUNDS = {
    "player/audio/step.wav": "step.wav",
    "player/audio/jump.wav": "jump.wav",
    "player/audio/land.wav": "land.wav",
    "player/audio/shoot.wav": "shoot.wav",
    "player/bullet/bullet_explode.wav": "bullet_explode.wav",
    "enemies/red_robot/audio/explosion.wav": "robot_explosion.wav",
    "enemies/red_robot/audio/hit.wav": "robot_hit.wav",
    "enemies/red_robot/audio/shoot.wav": "robot_shoot.wav",
    "enemies/red_robot/audio/charge.wav": "robot_charge.wav",
    "enemies/red_robot/audio/walk.wav": "robot_walk.wav",
    "level/level_music.ogg": "music.ogg",
    "menu/menu_intro_music.ogg": "menu_music.ogg",
}


def load_glb(path):
    """(gltf json, binary chunk) of a GLB file."""
    data = open(path, "rb").read()
    if data[:4] != b"glTF":
        raise SystemExit(f"{path} is not a GLB file")
    jlen = struct.unpack("<I", data[12:16])[0]
    doc = json.loads(data[20 : 20 + jlen])
    rest = data[20 + jlen :]
    blob = b""
    if rest:
        blen = struct.unpack("<I", rest[:4])[0]
        blob = rest[8 : 8 + blen]
    return doc, blob


def view_bytes(doc, blob, index):
    view = doc["bufferViews"][index]
    start = view.get("byteOffset", 0)
    return blob[start : start + view["byteLength"]]


def prune_accessors(doc):
    """Drops accessors nothing references (after attributes were removed)."""
    refs = []  # (container, key) pairs holding accessor indices
    for mesh in doc.get("meshes", []):
        for prim in mesh["primitives"]:
            refs += [(prim["attributes"], k) for k in prim["attributes"]]
            if "indices" in prim:
                refs.append((prim, "indices"))
            for target in prim.get("targets", []):
                refs += [(target, k) for k in target]
    for skin in doc.get("skins", []):
        if "inverseBindMatrices" in skin:
            refs.append((skin, "inverseBindMatrices"))
    for anim in doc.get("animations", []):
        for sampler in anim["samplers"]:
            refs += [(sampler, "input"), (sampler, "output")]
    remap = {}
    accessors = []
    for container, key in refs:
        old = container[key]
        if old not in remap:
            remap[old] = len(accessors)
            accessors.append(doc["accessors"][old])
        container[key] = remap[old]
    doc["accessors"] = accessors


def narrow_indices(doc, blob):
    """Rewrites 32-bit index buffers of primitives with fewer than 65536
    vertices as 16-bit (half the size). Returns the extended binary chunk."""
    out = bytearray(blob)
    for mesh in doc.get("meshes", []):
        for prim in mesh["primitives"]:
            if "indices" not in prim:
                continue
            acc = doc["accessors"][prim["indices"]]
            if acc["componentType"] != 5125 or acc.get("sparse"):
                continue
            view = doc["bufferViews"][acc["bufferView"]]
            start = view.get("byteOffset", 0) + acc.get("byteOffset", 0)
            values = struct.unpack_from(f"<{acc['count']}I", blob, start)
            if values and max(values) >= 65535:
                continue
            data = struct.pack(f"<{len(values)}H", *values)
            while len(out) % 4:
                out.append(0)
            doc["bufferViews"].append({"buffer": 0, "byteOffset": len(out), "byteLength": len(data), "target": 34963})
            out.extend(data)
            new = dict(acc)
            new["componentType"] = 5123
            new["bufferView"] = len(doc["bufferViews"]) - 1
            new.pop("byteOffset", None)
            doc["accessors"].append(new)
            prim["indices"] = len(doc["accessors"]) - 1
    prune_accessors(doc)
    return bytes(out)


def write_glb(path, doc, blob):
    """Writes `doc` with the buffer views it still references packed into one
    binary chunk (views only images used are dropped with them)."""
    used = set()
    for acc in doc.get("accessors", []):
        if "bufferView" in acc:
            used.add(acc["bufferView"])
        sparse = acc.get("sparse")
        if sparse:
            used.add(sparse["indices"]["bufferView"])
            used.add(sparse["values"]["bufferView"])
    for img in doc.get("images", []):
        if "bufferView" in img:
            used.add(img["bufferView"])
    remap = {}
    out_blob = bytearray()
    views = []
    # Identical views (Godot writes each mesh instance's arrays again) are
    # stored once.
    by_content = {}
    for i, view in enumerate(doc.get("bufferViews", [])):
        if i not in used:
            continue
        data = view_bytes(doc, blob, i)
        v = {k: val for k, val in view.items() if k not in ("buffer", "byteOffset")}
        key = (hashlib.sha1(data).digest(), json.dumps(v, sort_keys=True))
        if key in by_content:
            remap[i] = by_content[key]
            continue
        while len(out_blob) % 4:
            out_blob.append(0)
        v["buffer"] = 0
        v["byteOffset"] = len(out_blob)
        out_blob.extend(data)
        remap[i] = len(views)
        by_content[key] = remap[i]
        views.append(v)
    for acc in doc.get("accessors", []):
        if "bufferView" in acc:
            acc["bufferView"] = remap[acc["bufferView"]]
        sparse = acc.get("sparse")
        if sparse:
            sparse["indices"]["bufferView"] = remap[sparse["indices"]["bufferView"]]
            sparse["values"]["bufferView"] = remap[sparse["values"]["bufferView"]]
    for img in doc.get("images", []):
        if "bufferView" in img:
            img["bufferView"] = remap[img["bufferView"]]
    doc["bufferViews"] = views
    while len(out_blob) % 4:
        out_blob.append(0)
    doc["buffers"] = [{"byteLength": len(out_blob)}]
    js = json.dumps(doc, separators=(",", ":")).encode()
    while len(js) % 4:
        js += b" "
    total = 12 + 8 + len(js) + 8 + len(out_blob)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(struct.pack("<III", 0x46546C67, 2, total))
        f.write(struct.pack("<II", len(js), 0x4E4F534A))
        f.write(js)
        f.write(struct.pack("<II", len(out_blob), 0x004E4942))
        f.write(out_blob)
    print(f"wrote {os.path.relpath(path)} ({total // 1024} KiB)")


class Textures:
    """Writes every distinct image once into assets/textures."""

    def __init__(self):
        self.by_hash = {}
        self.names = set()
        shutil.rmtree(os.path.join(ASSETS, "textures"), ignore_errors=True)
        os.makedirs(os.path.join(ASSETS, "textures"))

    def add(self, data, name, needs_alpha):
        key = hashlib.sha1(data).hexdigest()
        if key in self.by_hash:
            return self.by_hash[key]
        im = Image.open(io.BytesIO(data))
        im.load()
        if max(im.size) > MAX_TEXTURE:
            scale = MAX_TEXTURE / max(im.size)
            im = im.resize(
                (max(1, round(im.width * scale)), max(1, round(im.height * scale))),
                Image.LANCZOS,
            )
        has_alpha = im.mode in ("RGBA", "LA", "P") and im.convert("RGBA").getextrema()[3][0] < 255
        base = "".join(c if c.isalnum() or c in "_-" else "_" for c in (name or "texture")).lower()
        stem = base
        n = 2
        while stem in self.names:
            stem = f"{base}_{n}"
            n += 1
        self.names.add(stem)
        if needs_alpha and has_alpha:
            file = stem + ".png"
            im.convert("RGBA").save(os.path.join(ASSETS, "textures", file), "PNG", optimize=True)
        else:
            file = stem + ".jpg"
            quality = 92 if "normal" in stem else 88
            im.convert("RGB").save(os.path.join(ASSETS, "textures", file), "JPEG", quality=quality)
        self.by_hash[key] = file
        return file


def alpha_images(doc):
    """Indices of images used as base colour by a blended or masked material."""
    out = set()
    for mat in doc.get("materials", []):
        if mat.get("alphaMode", "OPAQUE") == "OPAQUE":
            continue
        tex = mat.get("pbrMetallicRoughness", {}).get("baseColorTexture")
        if tex is not None:
            src = doc["textures"][tex["index"]].get("source")
            if src is not None:
                out.add(src)
    return out


def srgb_to_linear(c):
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def godot_materials(raw):
    """Godot's material settings by material name, from every node dump."""
    out = {}
    for file in sorted(os.listdir(raw)):
        if file.endswith(".json"):
            for node in json.load(open(os.path.join(raw, file)))["nodes"]:
                for mat in node.get("materials", []):
                    if mat.get("name"):
                        out.setdefault(mat["name"], mat)
    return out


def fix_emission(doc, materials):
    """Rebuilds each material's emission from Godot's own values. Godot's
    glTF export converts emission colours the wrong way (linear to sRGB:
    orange 1, 0.56, 0 becomes 1, 0.78, 0) and writes a zero factor for
    textured emission with a black colour, which Godot adds to the texture
    (emission_operator ADD) but glTF multiplies, losing the light strips."""
    for mat in doc.get("materials", []):
        g = materials.get(mat.get("name"))
        if g is None or g.get("class") != "StandardMaterial3D":
            continue
        ext = mat.setdefault("extensions", {})
        if not g.get("emission_enabled"):
            mat.pop("emissiveFactor", None)
            mat.pop("emissiveTexture", None)
            ext.pop("KHR_materials_emissive_strength", None)
        else:
            color = [srgb_to_linear(c) for c in g["emission"][:3]]
            if "emissiveTexture" in mat and max(color) == 0.0:
                color = [1.0, 1.0, 1.0]
            mat["emissiveFactor"] = color
            strength = g.get("emission_energy_multiplier", 1.0)
            if strength != 1.0:
                ext["KHR_materials_emissive_strength"] = {"emissiveStrength": strength}
            else:
                ext.pop("KHR_materials_emissive_strength", None)
        if not ext:
            mat.pop("extensions", None)
    used = any("KHR_materials_emissive_strength" in m.get("extensions", {}) for m in doc.get("materials", []))
    exts = [e for e in doc.get("extensionsUsed", []) if e != "KHR_materials_emissive_strength"]
    if used:
        exts.append("KHR_materials_emissive_strength")
    doc["extensionsUsed"] = exts


def convert_model(raw, name, textures, materials):
    doc, blob = load_glb(os.path.join(raw, name + ".glb"))
    fix_emission(doc, materials)
    alpha = alpha_images(doc)
    for i, img in enumerate(doc.get("images", [])):
        data = view_bytes(doc, blob, img["bufferView"])
        file = textures.add(data, img.get("name"), i in alpha)
        doc["images"][i] = {"uri": "../textures/" + file, "name": img.get("name", file)}
    # Ember generates tangents (MikkTSpace) and uses one UV set; Godot's
    # exporter writes white vertex colours the materials never used.
    for mesh in doc.get("meshes", []):
        for prim in mesh["primitives"]:
            for attr in ("TANGENT", "TEXCOORD_1", "COLOR_0"):
                prim["attributes"].pop(attr, None)
    # Clips the artists marked as not for export ("-noexp", "borrar" = delete).
    if "animations" in doc:
        doc["animations"] = [a for a in doc["animations"]
                             if "noexp" not in a.get("name", "") and not a.get("name", "").startswith("borrar")]
    prune_accessors(doc)
    blob = narrow_indices(doc, blob)
    # Godot's physics bodies and shapes are rebuilt from the node dumps; the
    # collider nodes stay (as empty nodes) so node indices keep their meaning.
    for node in doc.get("nodes", []):
        ext = node.get("extensions", {})
        for key in [k for k in ext if k.startswith("OMI_")]:
            del ext[key]
        if not ext:
            node.pop("extensions", None)
    exts = doc.get("extensions", {})
    for key in [k for k in exts if k.startswith("OMI_")]:
        del exts[key]
    if not exts:
        doc.pop("extensions", None)
    for key in ("extensionsUsed", "extensionsRequired"):
        kept = [e for e in doc.get(key, []) if not e.startswith("OMI_")]
        if kept:
            doc[key] = kept
        else:
            doc.pop(key, None)
    write_glb(os.path.join(ASSETS, "models", name + ".glb"), doc, blob)
    write_import_settings(name)


def write_import_settings(name):
    """The model's import settings: generated levels of detail for LOD_MODELS
    (no file, the defaults, for the others)."""
    path = os.path.join(ASSETS, "models", name + ".glb.import.ron")
    if name in LOD_MODELS:
        with open(path, "w") as f:
            f.write(LOD_SETTINGS)
        print(f"wrote {os.path.relpath(path)}")
    elif os.path.exists(path):
        os.remove(path)


# ---------------------------------------------------------------------------
# Node dumps -> compact data for the scene generator


def round_list(v, digits=5):
    return [round(x, digits) for x in v]


LIGHT_KEYS = [
    "light_color", "light_energy", "light_indirect_energy", "light_specular", "light_negative",
    "shadow_enabled", "shadow_bias", "shadow_normal_bias", "omni_range", "omni_attenuation",
    "spot_range", "spot_attenuation", "spot_angle", "spot_angle_attenuation",
    "light_bake_mode", "distance_fade_enabled",
]


def pick(props, keys):
    return {k: props[k] for k in keys if k in props}


def level_data(raw):
    level = json.load(open(os.path.join(raw, "level.json")))
    nodes = level["nodes"]
    by_path = {n["path"]: n for n in nodes}

    def parent_of(path):
        return by_path.get(path.rsplit("/", 1)[0]) if "/" in path else None

    colliders = []
    trimeshes = []  # unique face arrays
    trimesh_index = {}
    for n in nodes:
        if n["type"] not in ("CollisionShape3D", "CollisionPolygon3D") or "shape" not in n:
            continue
        if n["props"].get("disabled"):
            continue
        body = parent_of(n["path"])
        if body is None or body["type"] not in ("StaticBody3D", "AnimatableBody3D"):
            continue
        if any(n["path"].startswith(p) for p in ("FlyingForklifts", "SpawnedNodes")):
            continue
        shape = dict(n["shape"])
        if shape["type"] == "concave":
            faces = shape.pop("faces")
            key = hashlib.sha1(json.dumps(round_list(faces, 4)).encode()).hexdigest()
            if key not in trimesh_index:
                trimesh_index[key] = len(trimeshes)
                trimeshes.append(faces)
            shape["mesh"] = trimesh_index[key]
        colliders.append({
            "path": n["path"],
            "global": round_list(n["global"]),
            "layer": body.get("layer", 1),
            "mask": body.get("mask", 1),
            "shape": shape,
        })

    lights = []
    for n in nodes:
        if n["type"] in ("OmniLight3D", "SpotLight3D", "DirectionalLight3D") and not n["path"].startswith("FlyingForklifts"):
            lights.append({
                "path": n["path"], "type": n["type"], "global": round_list(n["global"]),
                "visible": n.get("visible", True), **pick(n["props"], LIGHT_KEYS),
            })

    def markers(prefix):
        return [round_list(n["global"]) for n in nodes if n["path"].startswith(prefix + "/") and n["type"] == "Marker3D"]

    probes = [
        {"global": round_list(n["global"]), **pick(n["props"], ["size", "origin_offset", "box_projection", "intensity", "max_distance", "interior", "ambient_mode", "ambient_color"])}
        for n in nodes if n["type"] == "ReflectionProbe"
    ]
    particles = [
        {"path": n["path"], "global": round_list(n["global"]), "props": n["props"]}
        for n in nodes if n["type"] in ("CPUParticles3D", "GPUParticles3D") and not n["path"].startswith("FlyingForklifts")
    ]
    voxel_gi = [{"global": round_list(n["global"]), **pick(n["props"], ["size", "subdiv"])} for n in nodes if n["type"] == "VoxelGI"]
    forklifts = [
        {"global": round_list(n["global"])}
        for n in nodes if n["path"].startswith("FlyingForklifts/FlyingForklift") and n["path"].count("/") == 1
    ]
    environment = json.load(open(os.path.join(raw, "environment.json"))) if os.path.exists(os.path.join(raw, "environment.json")) else None
    write_data("level.json", {
        "colliders": colliders,
        "lights": lights,
        "robot_spawns": markers("RobotSpawnpoints"),
        "player_spawns": markers("PlayerSpawnpoints"),
        "reflection_probes": probes,
        "voxel_gi": voxel_gi,
        "particles": particles,
        "forklifts": forklifts,
        "environment": environment,
    })
    collision_glb(trimeshes)


def collision_glb(trimeshes):
    """One mesh (and node) per distinct trimesh collider."""
    blob = bytearray()
    doc = {"asset": {"version": "2.0", "generator": "tps_demo make_assets.py"},
           "scene": 0, "scenes": [{"nodes": list(range(len(trimeshes)))}],
           "nodes": [], "meshes": [], "accessors": [], "bufferViews": []}
    for i, faces in enumerate(trimeshes):
        count = len(faces) // 3
        pos = struct.pack(f"<{len(faces)}f", *faces)
        lo = [min(faces[a::3]) for a in range(3)]
        hi = [max(faces[a::3]) for a in range(3)]
        while len(blob) % 4:
            blob.append(0)
        doc["bufferViews"].append({"buffer": 0, "byteOffset": len(blob), "byteLength": len(pos), "target": 34962})
        blob.extend(pos)
        doc["accessors"].append({"bufferView": len(doc["bufferViews"]) - 1, "componentType": 5126, "count": count, "type": "VEC3", "min": lo, "max": hi})
        doc["meshes"].append({"name": f"collider_{i}", "primitives": [{"attributes": {"POSITION": len(doc["accessors"]) - 1}}]})
        doc["nodes"].append({"name": f"collider_{i}", "mesh": i})
    write_glb(os.path.join(ASSETS, "models", "collision.glb"), doc, bytes(blob))


def rig_data(raw, name, keep_types):
    """The nodes of a character scene the generator needs (types in
    `keep_types`, every bone attachment and collision shape), with the
    properties of each and the animation-tree graph."""
    dump = json.load(open(os.path.join(raw, name + ".json")))
    out = []
    for n in dump["nodes"]:
        if n["type"] in keep_types or "shape" in n or n["type"] == "BoneAttachment3D":
            entry = {k: n[k] for k in ("path", "type", "local", "global", "bone", "shape", "layer", "mask", "visible", "instance") if k in n}
            entry["props"] = {k: v for k, v in n["props"].items() if not isinstance(v, dict) or "resource" in v}
            if n["type"] == "AnimationPlayer" and "animations" in n:
                # Only the small hand-made animations (camera, shoot, explode);
                # the imported model clips are in the glTF.
                entry["animations"] = {k: v for k, v in n["animations"].items() if len(json.dumps(v)) < 200_000}
            out.append(entry)
    write_data(name + ".json", {"scene": dump["scene"], "nodes": out})


def write_data(file, data):
    os.makedirs(DATA, exist_ok=True)
    path = os.path.join(DATA, file)
    with open(path, "w") as f:
        json.dump(data, f, indent=1, sort_keys=True)
        f.write("\n")
    print(f"wrote {os.path.relpath(path)} ({os.path.getsize(path) // 1024} KiB)")


RIG_TYPES = {
    "CharacterBody3D", "RigidBody3D", "Area3D", "Camera3D", "SpringArm3D", "Marker3D",
    "CPUParticles3D", "GPUParticles3D", "OmniLight3D", "SpotLight3D", "AnimationPlayer",
    "AnimationTree", "Timer", "AudioStreamPlayer", "AudioStreamPlayer3D", "Node3D",
    "MeshInstance3D", "Decal", "RayCast3D", "TextureRect", "ColorRect",
}


def main():
    args = sys.argv[1:]
    tmp = None
    if len(args) in (2, 3) and args[0] == "--raw":
        raw = os.path.abspath(args[1])
        demo = os.path.abspath(args[2]) if len(args) == 3 else None
    elif len(args) == 2:
        godot, demo = (os.path.abspath(a) for a in args)
        tmp = tempfile.mkdtemp()
        raw = os.path.join(tmp, "raw")
        script = os.path.join(demo, "ember_export.gd")
        shutil.copy(os.path.join(HERE, "godot", "export.gd"), script)
        subprocess.run([godot, "--headless", "--path", demo, "--import"], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run([godot, "--headless", "--path", demo, "--script", "res://ember_export.gd", "--", raw], check=True)
        os.remove(script)
    else:
        print(__doc__)
        sys.exit(2)
    try:
        textures = Textures()
        materials = godot_materials(raw)
        for name in MODELS:
            convert_model(raw, name, textures, materials)
        level_data(raw)
        rig_data(raw, "player", RIG_TYPES)
        rig_data(raw, "red_robot", RIG_TYPES)
        rig_data(raw, "bullet", RIG_TYPES)
        rig_data(raw, "forklift", RIG_TYPES)
        rig_data(raw, "impact", RIG_TYPES)
        if demo is not None:
            for src, dst in EXTRA_TEXTURES.items():
                im = Image.open(os.path.join(demo, src))
                im.thumbnail((MAX_TEXTURE, MAX_TEXTURE), Image.LANCZOS)
                if dst.endswith(".jpg"):
                    im.convert("RGB").save(os.path.join(ASSETS, "textures", dst), "JPEG", quality=90)
                else:
                    im.save(os.path.join(ASSETS, "textures", dst), optimize=True)
            os.makedirs(os.path.join(ASSETS, "sounds"), exist_ok=True)
            for src, dst in SOUNDS.items():
                if os.path.exists(os.path.join(demo, src)):
                    shutil.copy(os.path.join(demo, src), os.path.join(ASSETS, "sounds", dst))
                else:
                    print(f"missing sound {src}")
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
