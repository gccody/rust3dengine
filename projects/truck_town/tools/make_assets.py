#!/usr/bin/env python3
"""Converts the assets of Godot's Truck Town demo for the Ember port.

    python3 projects/truck_town/tools/make_assets.py <godot-demo-projects>/3d/truck_town

Writes into projects/truck_town/assets/:

* models/town.glb            the town (terrain, roads, race track, ramps,
                             houses) without its collision nodes, WebP textures
                             re-encoded as JPEG;
* models/town_collision.glb  one node per collider of the town (the meshes its
                             OMI_physics_shape trimeshes point at, under the
                             same parent transforms), for Ember TriMesh
                             mesh colliders;
* models/vehicles.glb        the demo's vehicles/meshes/meshes.glb with the
                             trailer texture (vehicles/truck_trailer.png) put
                             on its truck_trailer material, as the demo's
                             trailer_truck.tscn does;
* models/tree.glb, lamp.glb  the Sketchfab tree and lamp, packed into GLBs;
* textures/                  the blob shadow, smoke, turbo meter and car
                             selection images;
* sounds/                    the engine, impact, horn and ambient sounds.

Ember now reads EXT_texture_webp and OMI_physics_* itself (placing the model
creates its colliders), but this port predates that and keeps its converted
files: textures become JPEG/PNG and colliders become a separate model whose
nodes the scene references explicitly. Everything else (materials, UVs, node
transforms) is copied unchanged.
"""

import io
import json
import os
import shutil
import struct
import sys
import urllib.parse

from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
ASSETS = os.path.join(os.path.dirname(HERE), "assets")


def load(path):
    """(gltf json, list of buffer bytes, base dir) of a .gltf or .glb file."""
    base = os.path.dirname(path)
    data = open(path, "rb").read()
    if data[:4] == b"glTF":
        jlen = struct.unpack("<I", data[12:16])[0]
        doc = json.loads(data[20 : 20 + jlen])
        rest = data[20 + jlen :]
        buffers = []
        if rest:
            blen = struct.unpack("<I", rest[:4])[0]
            buffers.append(rest[8 : 8 + blen])
        return doc, buffers, base
    doc = json.loads(data)
    buffers = []
    for b in doc.get("buffers", []):
        uri = urllib.parse.unquote(b["uri"])
        buffers.append(open(os.path.join(base, uri), "rb").read())
    return doc, buffers, base


def image_bytes(doc, buffers, base, index):
    """The encoded bytes of image `index`."""
    img = doc["images"][index]
    if "uri" in img:
        return open(os.path.join(base, urllib.parse.unquote(img["uri"])), "rb").read()
    view = doc["bufferViews"][img["bufferView"]]
    start = view.get("byteOffset", 0)
    return buffers[view["buffer"]][start : start + view["byteLength"]]


def reencode(data):
    """(bytes, mime) of an image Ember can decode: PNG and JPEG stay, WebP
    becomes JPEG (opaque) or PNG (with alpha)."""
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return data, "image/png"
    if data[:3] == b"\xff\xd8\xff":
        return data, "image/jpeg"
    im = Image.open(io.BytesIO(data))
    out = io.BytesIO()
    if im.mode in ("RGBA", "LA", "P"):
        im.convert("RGBA").save(out, "PNG", optimize=True)
        return out.getvalue(), "image/png"
    im.convert("RGB").save(out, "JPEG", quality=92)
    return out.getvalue(), "image/jpeg"


def write_glb(path, doc, buffers, base, extra_images=()):
    """Packs `doc` into one GLB: every buffer view is copied into a single
    binary chunk and every image (plus `extra_images`, (bytes, mime) pairs
    appended to doc["images"] by the caller) is embedded."""
    blob = bytearray()

    def append(data):
        while len(blob) % 4:
            blob.append(0)
        start = len(blob)
        blob.extend(data)
        return start

    views = []
    for view in doc.get("bufferViews", []):
        src = buffers[view["buffer"]]
        start = view.get("byteOffset", 0)
        data = src[start : start + view["byteLength"]]
        v = dict(view)
        v["buffer"] = 0
        v["byteOffset"] = append(data)
        views.append(v)
    images = []
    extra = list(extra_images)
    for i, img in enumerate(doc.get("images", [])):
        if i < len(doc.get("images", [])) - len(extra):
            data, mime = reencode(image_bytes(doc, buffers, base, i))
        else:
            data, mime = extra[i - (len(doc["images"]) - len(extra))]
        views.append({"buffer": 0, "byteOffset": append(data), "byteLength": len(data)})
        entry = {"bufferView": len(views) - 1, "mimeType": mime}
        if "name" in img:
            entry["name"] = img["name"]
        images.append(entry)
    out = dict(doc)
    out["bufferViews"] = views
    if images:
        out["images"] = images
    while len(blob) % 4:
        blob.append(0)
    out["buffers"] = [{"byteLength": len(blob)}]
    for key in ("extensionsUsed", "extensionsRequired"):
        kept = [e for e in out.get(key, []) if not e.startswith(("OMI_", "EXT_texture_webp"))]
        if kept:
            out[key] = kept
        else:
            out.pop(key, None)
    out.pop("extensions", None)
    js = json.dumps(out, separators=(",", ":")).encode()
    while len(js) % 4:
        js += b" "
    total = 12 + 8 + len(js) + 8 + len(blob)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(struct.pack("<III", 0x46546C67, 2, total))
        f.write(struct.pack("<II", len(js), 0x4E4F534A))
        f.write(js)
        f.write(struct.pack("<II", len(blob), 0x004E4942))
        f.write(blob)
    print(f"wrote {os.path.relpath(path)} ({total // 1024} KiB)")


def webp_textures(doc):
    """Points every texture at its EXT_texture_webp source."""
    for tex in doc.get("textures", []):
        webp = tex.get("extensions", {}).pop("EXT_texture_webp", None)
        if webp is not None:
            tex["source"] = webp["source"]
        if not tex.get("extensions"):
            tex.pop("extensions", None)


def collider_mesh(doc, node):
    """The trimesh mesh index of an OMI_physics_body collider node."""
    body = node.get("extensions", {}).get("OMI_physics_body", {})
    shape = body.get("collider", {}).get("shape")
    if shape is None:
        return None
    s = doc["extensions"]["OMI_physics_shape"]["shapes"][shape]
    return s.get("trimesh", {}).get("mesh")


def town(src):
    doc, buffers, base = load(os.path.join(src, "town/model/town_model.gltf"))
    webp_textures(doc)
    visual = json.loads(json.dumps(doc))
    collision = json.loads(json.dumps(doc))
    for i, node in enumerate(doc["nodes"]):
        mesh = collider_mesh(doc, node)
        is_collider = "OMI_physics_body" in node.get("extensions", {})
        v = visual["nodes"][i]
        c = collision["nodes"][i]
        v.pop("extensions", None)
        c.pop("extensions", None)
        c.pop("mesh", None)
        if is_collider and mesh is not None:
            c["mesh"] = mesh
    # The collision model needs no materials or textures.
    for m in collision["meshes"]:
        for p in m["primitives"]:
            p.pop("material", None)
            for k in [a for a in p["attributes"] if a != "POSITION"]:
                del p["attributes"][k]
    for key in ("materials", "textures", "images", "samplers"):
        collision.pop(key, None)
    write_glb(os.path.join(ASSETS, "models/town.glb"), visual, buffers, base)
    write_glb(os.path.join(ASSETS, "models/town_collision.glb"), collision, buffers, base)


def vehicles(src):
    doc, buffers, base = load(os.path.join(src, "vehicles/meshes/meshes.glb"))
    trailer = open(os.path.join(src, "vehicles/truck_trailer.png"), "rb").read()
    doc.setdefault("images", []).append({"name": "truck_trailer"})
    doc.setdefault("textures", []).append({"source": len(doc["images"]) - 1})
    for m in doc["materials"]:
        if m.get("name") == "truck_trailer":
            pbr = m.setdefault("pbrMetallicRoughness", {})
            pbr["baseColorTexture"] = {"index": len(doc["textures"]) - 1}
            pbr["roughnessFactor"] = 0.6
    write_glb(
        os.path.join(ASSETS, "models/vehicles.glb"), doc, buffers, base, [(trailer, "image/png")]
    )


def packed(src, rel, out):
    doc, buffers, base = load(os.path.join(src, rel))
    write_glb(os.path.join(ASSETS, out), doc, buffers, base)


def copy(src, rel, out):
    dst = os.path.join(ASSETS, out)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    data = open(os.path.join(src, rel), "rb").read()
    if rel.endswith(".webp"):
        data, _ = reencode(data)
    open(dst, "wb").write(data)
    print(f"wrote {os.path.relpath(dst)}")


def main():
    if len(sys.argv) != 2 or not os.path.isfile(os.path.join(sys.argv[1], "project.godot")):
        print(__doc__)
        sys.exit(1)
    src = sys.argv[1]
    town(src)
    vehicles(src)
    packed(src, "town/tree/scene.gltf", "models/tree.glb")
    packed(src, "town/lamp/scene.gltf", "models/lamp.glb")
    for name in ("blob_shadow.png", "particle_smoke.png"):
        copy(src, f"vehicles/{name}", f"textures/{name}")
    copy(src, "town/ui/turbometer.webp", "textures/turbometer.png")
    copy(src, "town/ui/turbometer_background.webp", "textures/turbometer_background.png")
    # The car selection screen's title and vehicle pictures.
    for name in ("choose_van", "choose_trailer", "choose_tow"):
        copy(src, f"car_select/{name}.png", f"textures/{name}.png")
    copy(src, "trucktown.png", "textures/truck_town_title.png")
    for name in ("engine", "honk_1", "honk_2", "honk_3", "impact_1", "impact_2", "impact_3", "impact_4"):
        copy(src, f"vehicles/{name}.wav", f"sounds/{name}.wav")
    for mood in ("sunrise", "day", "sunset", "night"):
        copy(src, f"town/sound/mood_{mood}.ogg", f"sounds/mood_{mood}.ogg")
    # Licences of the third-party models travel with them.
    for rel, out in (("town/tree/license.txt", "models/tree_LICENSE.txt"),
                     ("town/lamp/license.txt", "models/lamp_LICENSE.txt")):
        shutil.copyfile(os.path.join(src, rel), os.path.join(ASSETS, out))


if __name__ == "__main__":
    main()
