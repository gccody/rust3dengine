#!/usr/bin/env python3
"""Generates scenes/ui_demo.scene.ron: the retained-UI demo (main menu with a quality dropdown,
pause menu, HUD with health bar, ammo, minimap frame and a right-to-left (Hebrew) greeting, and
a depth-tested world-space health bar over a cube).

Run from the project directory: python3 tools/make_ui_demo_scene.py
"""

import os

ACCENT = (0.95, 0.45, 0.15, 1.0)
DARK = (0.22, 0.25, 0.32, 1.0)
FIELD = (0.13, 0.15, 0.2, 1.0)

entities = []
ids = {}


def fmt(v):
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, float):
        return repr(round(v, 6))
    if isinstance(v, int):
        return str(v)
    if isinstance(v, str):
        if v.startswith("@"):
            return v[1:]  # raw RON (enum variants, entity ids)
        return '"' + v.replace("\\", "\\\\").replace('"', '\\"') + '"'
    if isinstance(v, tuple):
        return "(" + ", ".join(fmt(float(x)) for x in v) + ")"
    if isinstance(v, list):
        return "[" + ", ".join(fmt(x) for x in v) + "]"
    if isinstance(v, dict):
        return "(" + ", ".join(f"{k}: {fmt(x)}" for k, x in v.items()) + ")"
    raise TypeError(v)


def ent(name, parent=None, **components):
    eid = len(entities) + 1
    ids[name] = eid
    comps = {"name": name}
    if parent is not None:
        comps["parent"] = f"@{ids[parent]}"
    comps.update(components)
    entities.append((eid, comps))
    return eid


def rect(amin=(0.5, 0.5), amax=None, pivot=(0.5, 0.5), pos=(0.0, 0.0), size=(100.0, 100.0), **extra):
    r = {
        "anchor_min": amin,
        "anchor_max": amax if amax is not None else amin,
        "pivot": pivot,
        "position": pos,
        "size": size,
    }
    r.update(extra)
    return r


STRETCH = dict(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(0.0, 0.0))


def sliced(color, image="assets/ui/panel.png", **extra):
    d = {"image": image, "color": color, "slice_border": (10.0, 10.0, 10.0, 10.0)}
    d.update(extra)
    return d


def label(name, parent, text, size=28.0, **extra):
    t = {"text": text, "size": size, "align": "@Center", "valign": "@Middle", "wrap": False}
    t.update(extra)
    return ent(name, parent, ui_rect=rect(**STRETCH), ui_text=t)


def button(name, parent, text, color):
    ent(
        name,
        parent,
        ui_rect=rect(),
        ui_image=sliced(color),
        ui_button={},
        ui_layout_element={"preferred_size": (-1.0, 64.0)},
    )
    label(name.replace("Button", "Label"), name, text, 30.0, font="assets/fonts/Inter-SemiBold.ttf")


# --- 3D context -----------------------------------------------------------------------------
ent(
    "Main Camera",
    transform={"translation": (0.0, 2.0, 7.0), "rotation": (-0.0998, 0.0, 0.0, 0.995), "scale": (1.0, 1.0, 1.0)},
    camera={"fov_y_degrees": 60.0, "near": 0.1, "far": 200.0, "primary": True},
)
ent(
    "Sun",
    transform={"translation": (4.0, 8.0, 4.0), "rotation": (-0.39705, 0.381213, 0.185968, 0.813906), "scale": (1.0, 1.0, 1.0)},
    directional_light={"color": (1.0, 0.96, 0.9), "intensity": 2.5, "cast_shadows": True},
)
ent(
    "Floor",
    transform={"translation": (0.0, 0.0, 0.0), "rotation": (0.0, 0.0, 0.0, 1.0), "scale": (20.0, 1.0, 20.0)},
    mesh_renderer={"mesh": "@Primitive(Plane)", "material": {"base_color": (0.4, 0.42, 0.46, 1.0), "roughness": 0.9}},
)
ent(
    "Target Cube",
    transform={"translation": (0.0, 0.75, 0.0), "rotation": (0.0, 0.0, 0.0, 1.0), "scale": (1.5, 1.5, 1.5)},
    mesh_renderer={"mesh": "@Primitive(Cube)", "material": {"base_color": (0.8, 0.3, 0.2, 1.0), "roughness": 0.5}},
)
# World-space health bar: a billboard above the cube.
ent(
    "Cube Health",
    "Target Cube",
    transform={"translation": (0.0, 0.9, 0.0), "rotation": (0.0, 0.0, 0.0, 1.0), "scale": (0.667, 0.667, 0.667)},
    ui_canvas={"render_mode": "@WorldSpace", "reference_resolution": (200.0, 24.0), "world_scale": 0.008, "billboard": True},
)
ent("Cube Health Back", "Cube Health", ui_rect=rect(**STRETCH), ui_image={"color": (0.05, 0.05, 0.07, 0.85), "corner_radius": 4.0})
ent(
    "Cube Health Fill",
    "Cube Health",
    ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-6.0, -6.0)),
    ui_image={"color": (0.3, 0.85, 0.35, 1.0), "fill_method": "@Horizontal", "fill_amount": 1.0},
)

# --- HUD (shown once the game starts) ------------------------------------------------------
ent("HUD Canvas", ui_canvas={"sort_order": 0})
ent("HUD", "HUD Canvas", ui_rect=rect(**STRETCH, visible=False))
ent(
    "Health Frame",
    "HUD",
    ui_rect=rect(amin=(0.0, 0.0), pivot=(0.0, 0.0), pos=(40.0, 40.0), size=(420.0, 40.0)),
    ui_image=sliced((1.0, 1.0, 1.0, 0.9), image="assets/ui/frame.png"),
)
ent(
    "Health Fill",
    "Health Frame",
    ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-10.0, -10.0)),
    ui_image={"color": (0.3, 0.85, 0.35, 1.0), "fill_method": "@Horizontal", "fill_amount": 1.0},
)
label("Health Label", "Health Frame", "HP 100", 24.0, outline_width=1.5, outline_color=(0.0, 0.0, 0.0, 0.8))
ent(
    "Ammo",
    "HUD",
    ui_rect=rect(amin=(1.0, 1.0), pivot=(1.0, 1.0), pos=(-40.0, -30.0), size=(360.0, 80.0)),
    ui_text={
        "text": "30 <color=#9aa3b5>/ 90</color>",
        "font": "assets/fonts/JetBrainsMono-Regular.ttf",
        "size": 56.0,
        "align": "@Right",
        "valign": "@Bottom",
        "wrap": False,
        "rich_text": True,
        "outline_width": 2.0,
        "shadow_offset": (3.0, 3.0),
    },
)
ent(
    "Minimap",
    "HUD",
    ui_rect=rect(amin=(1.0, 0.0), pivot=(1.0, 0.0), pos=(-40.0, 40.0), size=(260.0, 260.0), clip_children=True),
    ui_image=sliced((0.85, 0.92, 1.0, 1.0), image="assets/ui/frame.png"),
)
ent(
    "Minimap Ground",
    "Minimap",
    ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-10.0, -10.0)),
    ui_image={"color": (0.05, 0.12, 0.1, 0.85), "corner_radius": 6.0},
)
ent(
    "Minimap Sweep",
    "Minimap",
    ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-10.0, -10.0)),
    ui_image={"color": (0.3, 1.0, 0.6, 0.25), "fill_method": "@Radial", "fill_amount": 0.0},
)
ent("Minimap Player", "Minimap", ui_rect=rect(size=(14.0, 14.0), rotation=45.0), ui_image={"color": ACCENT})
ent("Crosshair", "HUD", ui_rect=rect(size=(6.0, 6.0)), ui_image={"color": (1.0, 1.0, 1.0, 0.8), "raycast_target": False})

# Right-to-left text: a Hebrew greeting ("Good luck!") in a Hebrew font. The paragraph is
# laid out right to left; the "!" comes from the fallback font and lands on the left.
ent(
    "Greeting",
    "HUD",
    ui_rect=rect(amin=(0.5, 0.0), pivot=(0.5, 0.0), pos=(0.0, 36.0), size=(600.0, 60.0)),
    ui_text={
        "text": "בהצלחה!",
        "font": "assets/fonts/NotoSansHebrew-Regular.ttf",
        "size": 44.0,
        "align": "@Center",
        "wrap": False,
        "outline_width": 2.0,
        "raycast_target": False,
    },
)

# --- Menus ------------------------------------------------------------------------------------
ent("Menu Canvas", ui_canvas={"sort_order": 10}, script={"path": "scripts/ui_menu.spk"})
ent(
    "Main Menu",
    "Menu Canvas",
    ui_rect=rect(size=(560.0, 820.0)),
    ui_image=sliced((0.07, 0.08, 0.11, 0.94)),
    ui_layout={
        "kind": "@Vertical",
        "padding": (40.0, 36.0, 40.0, 36.0),
        "spacing": (0.0, 14.0),
        "child_align": "@Top",
        "expand_width": True,
    },
    # The panel grows with its content.
    ui_content_fit={"vertical": "@Preferred"},
)
label("Title", "Main Menu", "EMBER", 72.0, font="assets/fonts/Inter-SemiBold.ttf",
      color=ACCENT, outline_width=2.0, outline_color=(0.0, 0.0, 0.0, 0.6))
entities[-1][1]["ui_layout_element"] = {"preferred_size": (-1.0, 90.0)}
label("Subtitle", "Main Menu", "Mouse, keyboard (Tab, arrows, Enter) or both", 20.0,
      color=(0.65, 0.68, 0.75, 1.0), wrap=True)
entities[-1][1]["ui_layout_element"] = {"preferred_size": (-1.0, 30.0)}
button("Start Button", "Main Menu", "Start", ACCENT)
button("Options Button", "Main Menu", "Options", DARK)
button("Quit Button", "Main Menu", "Quit", DARK)

ent(
    "Volume Row",
    "Main Menu",
    ui_rect=rect(),
    ui_layout={"kind": "@Horizontal", "spacing": (16.0, 0.0), "expand_height": True, "expand_width": False},
    ui_layout_element={"preferred_size": (-1.0, 44.0)},
)
label("Volume Label", "Volume Row", "Volume", 24.0, align="@Left")
entities[-1][1]["ui_layout_element"] = {"preferred_size": (130.0, -1.0)}
ent(
    "Volume Slider",
    "Volume Row",
    ui_rect=rect(),
    ui_layout_element={"flexible": (1.0, -1.0)},
    ui_slider={"value": 0.8, "min": 0.0, "max": 1.0, "step": 0.05, "fill": "@0", "handle": "@0"},
)
ent("Track", "Volume Slider", ui_rect=rect(amin=(0.0, 0.5), amax=(1.0, 0.5), size=(0.0, 10.0)),
    ui_image={"color": FIELD, "corner_radius": 5.0})
ent("Fill Area", "Volume Slider", ui_rect=rect(amin=(0.0, 0.5), amax=(1.0, 0.5), size=(-20.0, 10.0)))
ent("Fill", "Fill Area", ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(0.0, 0.0)),
    ui_image={"color": ACCENT})
ent("Handle Area", "Volume Slider", ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-20.0, 0.0)))
ent("Handle", "Handle Area", ui_rect=rect(size=(20.0, 0.0)), ui_image=sliced((1.0, 1.0, 1.0, 1.0)))
slider = [c for i, c in entities if c["name"] == "Volume Slider"][0]
slider["ui_slider"]["fill"] = f"@{ids['Fill']}"
slider["ui_slider"]["handle"] = f"@{ids['Handle']}"

# A dropdown: the closed control is ordinary elements (background, a label the dropdown
# fills with the selected option, an arrow); the list opens over the menu below it.
ent(
    "Quality Row",
    "Main Menu",
    ui_rect=rect(),
    ui_layout={"kind": "@Horizontal", "spacing": (16.0, 0.0), "expand_height": True, "expand_width": False},
    ui_layout_element={"preferred_size": (-1.0, 48.0)},
)
label("Quality Label", "Quality Row", "Quality", 24.0, align="@Left")
entities[-1][1]["ui_layout_element"] = {"preferred_size": (130.0, -1.0)}
ent(
    "Quality Dropdown",
    "Quality Row",
    ui_rect=rect(),
    ui_image=sliced(FIELD),
    ui_layout_element={"flexible": (1.0, -1.0)},
    ui_dropdown={
        "options": ["Very Low", "Low", "Medium", "High", "Ultra", "Cinematic", "Custom"],
        "value": 3,
        "placeholder": "Choose...",
        "label": "@0",
        "item_height": 40.0,
        "max_visible_items": 5,
        "text_size": 22.0,
    },
)
ent(
    "Quality Text",
    "Quality Dropdown",
    ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), pivot=(0.0, 0.5), size=(-60.0, 0.0), pos=(16.0, 0.0)),
    ui_text={"size": 24.0, "valign": "@Middle", "wrap": False, "overflow": "@Ellipsis"},
)
ent(
    "Quality Arrow",
    "Quality Dropdown",
    ui_rect=rect(amin=(1.0, 0.5), pivot=(1.0, 0.5), pos=(-14.0, 0.0), size=(24.0, 24.0)),
    ui_text={"text": "▼", "size": 16.0, "align": "@Center", "valign": "@Middle", "wrap": False,
             "color": (0.75, 0.78, 0.85, 1.0), "raycast_target": False},
)
[c for i, c in entities if c["name"] == "Quality Dropdown"][0]["ui_dropdown"]["label"] = f"@{ids['Quality Text']}"

ent(
    "Name Field",
    "Main Menu",
    ui_rect=rect(),
    ui_image=sliced(FIELD),
    ui_text_field={"placeholder": "Enter your name", "max_length": 16, "text_entity": "@0"},
    ui_layout_element={"preferred_size": (-1.0, 52.0)},
)
ent(
    "Name Text",
    "Name Field",
    ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-28.0, 0.0)),
    ui_text={"size": 24.0, "valign": "@Middle", "wrap": False},
)
[c for i, c in entities if c["name"] == "Name Field"][0]["ui_text_field"]["text_entity"] = f"@{ids['Name Text']}"

ent(
    "Minimap Toggle",
    "Main Menu",
    ui_rect=rect(),
    ui_toggle={"is_on": True, "graphic": "@0"},
    ui_layout_element={"preferred_size": (-1.0, 40.0)},
)
ent("Box", "Minimap Toggle", ui_rect=rect(amin=(0.0, 0.5), pivot=(0.0, 0.5), size=(36.0, 36.0)),
    ui_image=sliced(FIELD))
ent("Checkmark", "Box", ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), size=(-6.0, -6.0)),
    ui_image={"image": "assets/ui/check.png", "color": ACCENT, "raycast_target": False})
[c for i, c in entities if c["name"] == "Minimap Toggle"][0]["ui_toggle"]["graphic"] = f"@{ids['Checkmark']}"
ent("Toggle Label", "Minimap Toggle", ui_rect=rect(amin=(0.0, 0.0), amax=(1.0, 1.0), pivot=(1.0, 0.5), size=(-52.0, 0.0)),
    ui_text={"text": "Show minimap", "size": 24.0, "valign": "@Middle", "wrap": False})
label("Credits", "Main Menu", "Fonts: Inter, JetBrains Mono, Noto Sans Hebrew (SIL OFL)", 18.0,
      color=(0.6, 0.62, 0.7, 1.0), overflow="@Ellipsis")
entities[-1][1]["ui_layout_element"] = {"preferred_size": (-1.0, 24.0)}
entities[-1][1]["ui_rect"]["visible"] = False

ent(
    "Pause Menu",
    "Menu Canvas",
    ui_rect=rect(size=(460.0, 330.0), visible=False),
    ui_image=sliced((0.07, 0.08, 0.11, 0.94)),
    ui_layout={"kind": "@Vertical", "padding": (40.0, 30.0, 40.0, 30.0), "spacing": (0.0, 16.0), "expand_width": True},
)
label("Paused Title", "Pause Menu", "Paused", 48.0, font="assets/fonts/Inter-SemiBold.ttf")
entities[-1][1]["ui_layout_element"] = {"preferred_size": (-1.0, 70.0)}
button("Resume Button", "Pause Menu", "Resume", ACCENT)
button("Main Menu Button", "Pause Menu", "Main Menu", DARK)


def main():
    lines = [
        "#![enable(implicit_some)]",
        "// Retained-UI demo, generated by tools/make_ui_demo_scene.py (edit that, not this).",
        "// Main menu (buttons, slider, dropdown, text field, toggle), pause menu (Escape), HUD",
        "// with a health bar, ammo counter, minimap frame and a Hebrew (right-to-left) greeting,",
        "// and a depth-tested world-space health bar.",
        "(",
        "  version: 1,",
        '  name: "UI Demo",',
        "  settings: (",
        "    gravity: (0.0, -9.81, 0.0),",
        "    environment: (",
        "      exposure_ev: -0.152,",
        "      show_skybox: false,",
        "      clear_color: (0.12, 0.14, 0.18),",
        "    ),",
        "  ),",
        "  entities: [",
    ]
    for eid, comps in entities:
        lines.append("    (")
        lines.append(f"      id: {eid},")
        for k, v in comps.items():
            lines.append(f"      {k}: {fmt(v)},")
        lines.append("    ),")
    lines += ["  ],", ")", ""]
    os.makedirs("scenes", exist_ok=True)
    with open(os.path.join("scenes", "ui_demo.scene.ron"), "w", encoding="utf-8") as f:
        f.write("\n".join(lines))


if __name__ == "__main__":
    main()
