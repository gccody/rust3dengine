# Exports Godot's TPS demo for the Ember port (run by tools/make_assets.py):
#
#   godot --headless --path <tps-demo> --script <this file> -- <out-dir>
#
# The demo's models only make sense after Godot's import (external materials,
# texture import settings, collision scenes built around the meshes), so the
# conversion reads them through Godot itself and writes:
#
# * <name>.glb    the visible meshes of a scene, materials resolved (surface
#                 overrides and external materials baked into the meshes),
#                 skeletons and animations included (glTF export);
# * <name>.json   every node of the scene: path, type, local and global
#                 transform and its plain properties, plus the data glTF has no
#                 place for (collision shapes, light ranges, particle settings).
#
# Nothing in the scenes runs: they are instantiated, never added to the tree,
# so global transforms are composed here from the local ones.
extends SceneTree

const SCENES := {
	"core": "res://level/geometry/scenes/core.tscn",
	"structure": "res://level/geometry/scenes/structure.tscn",
	"props": "res://level/geometry/scenes/props.tscn",
	"lights": "res://level/geometry/scenes/lights.tscn",
	"level": "res://level/level.tscn",
	"player": "res://player/player.tscn",
	"red_robot": "res://enemies/red_robot/red_robot.tscn",
	"bullet": "res://player/bullet/bullet.tscn",
	"door": "res://door/door.tscn",
	"forklift": "res://level/forklift/flying_forklift.tscn",
	"impact": "res://enemies/red_robot/laser/impact_effect/impact_effect.tscn",
	"part_disappear": "res://enemies/red_robot/parts/part_disappear_effect/part_disappear.tscn",
}

# Scenes whose meshes become one glTF each. Level pieces are exported without
# the instanced sub-scenes of other entries (level.tscn instances the pieces).
const MESH_SCENES := ["core", "structure", "props", "lights", "player", "red_robot", "bullet", "door", "forklift", "impact"]

var out_dir := ""


func _init() -> void:
	var args := OS.get_cmdline_user_args()
	if args.is_empty():
		printerr("usage: godot --headless --path <tps-demo> --script export.gd -- <out-dir>")
		quit(2)
		return
	out_dir = args[0]
	DirAccess.make_dir_recursive_absolute(out_dir)
	var failed := false
	for name in SCENES:
		var packed: PackedScene = load(SCENES[name])
		if packed == null:
			printerr("cannot load ", SCENES[name])
			failed = true
			continue
		var root: Node = packed.instantiate(PackedScene.GEN_EDIT_STATE_DISABLED)
		var nodes := []
		dump(root, root, Transform3D(), nodes)
		write_json(name + ".json", {"scene": SCENES[name], "nodes": nodes})
		if name in MESH_SCENES:
			if not export_meshes(name, root):
				failed = true
		root.free()
	for model in ["res://enemies/red_robot/parts/part_head.glb", "res://enemies/red_robot/parts/part_shield.glb", "res://enemies/red_robot/parts/ray.glb"]:
		var scene: Node = load(model).instantiate()
		if not export_meshes(model.get_file().get_basename(), scene):
			failed = true
		scene.free()
	print("EXPORT DONE")
	quit(1 if failed else 0)


func write_json(file: String, data) -> void:
	var f := FileAccess.open(out_dir.path_join(file), FileAccess.WRITE)
	f.store_string(JSON.stringify(data, " ", false))
	f.close()


func xform(t: Transform3D) -> Array:
	# Column-major 4x4 (glTF order).
	var b := t.basis
	return [b.x.x, b.x.y, b.x.z, 0.0, b.y.x, b.y.y, b.y.z, 0.0, b.z.x, b.z.y, b.z.z, 0.0, t.origin.x, t.origin.y, t.origin.z, 1.0]


func plain(v):
	# A JSON-friendly copy of a property value, or null for what is not data.
	match typeof(v):
		TYPE_BOOL, TYPE_INT, TYPE_FLOAT, TYPE_STRING, TYPE_STRING_NAME, TYPE_NODE_PATH:
			return v if typeof(v) in [TYPE_BOOL, TYPE_INT, TYPE_FLOAT] else str(v)
		TYPE_VECTOR2, TYPE_VECTOR2I:
			return [v.x, v.y]
		TYPE_VECTOR3, TYPE_VECTOR3I:
			return [v.x, v.y, v.z]
		TYPE_COLOR:
			return [v.r, v.g, v.b, v.a]
		TYPE_TRANSFORM3D:
			return xform(v)
		TYPE_PACKED_VECTOR2_ARRAY:
			var a := []
			for p in v:
				a.append([p.x, p.y])
			return a
		TYPE_OBJECT:
			if v is Resource and v.resource_path != "" and not v.resource_path.contains("::"):
				return {"resource": v.resource_path}
			if v is Resource:
				return {"class": v.get_class()}
	return null


func properties(node: Object) -> Dictionary:
	var props := {}
	for p in node.get_property_list():
		if not (p.usage & PROPERTY_USAGE_STORAGE) or p.name in ["transform", "script"]:
			continue
		var v = plain(node.get(p.name))
		if v != null:
			props[p.name] = v
	return props


func shape_data(shape: Shape3D) -> Dictionary:
	if shape is BoxShape3D:
		return {"type": "box", "size": plain(shape.size)}
	if shape is SphereShape3D:
		return {"type": "sphere", "radius": shape.radius}
	if shape is CapsuleShape3D:
		return {"type": "capsule", "radius": shape.radius, "height": shape.height}
	if shape is CylinderShape3D:
		return {"type": "cylinder", "radius": shape.radius, "height": shape.height}
	if shape is ConvexPolygonShape3D:
		var pts := []
		for p in shape.points:
			pts.append([p.x, p.y, p.z])
		return {"type": "convex", "points": pts}
	if shape is ConcavePolygonShape3D:
		var faces := []
		for p in shape.get_faces():
			faces.append_array([p.x, p.y, p.z])
		return {"type": "concave", "faces": faces}
	if shape is SeparationRayShape3D:
		return {"type": "ray", "length": shape.length}
	if shape is WorldBoundaryShape3D:
		return {"type": "plane"}
	return {"type": shape.get_class()}


func dump(node: Node, root: Node, parent_global: Transform3D, out: Array) -> void:
	var entry := {
		"path": str(root.get_path_to(node)),
		"name": str(node.name),
		"type": node.get_class(),
		"props": properties(node),
	}
	if node.scene_file_path != "" and node != root:
		entry["instance"] = node.scene_file_path
	var global := parent_global
	if node is Node3D:
		global = parent_global * node.transform
		entry["local"] = xform(node.transform)
		entry["global"] = xform(global)
		entry["visible"] = node.visible
	if node is BoneAttachment3D:
		entry["bone"] = node.bone_name
	if node is CollisionShape3D and node.shape:
		entry["shape"] = shape_data(node.shape)
	if node is CollisionObject3D:
		entry["layer"] = node.collision_layer
		entry["mask"] = node.collision_mask
	if node is MeshInstance3D and node.mesh:
		entry["mesh_aabb"] = [plain(node.mesh.get_aabb().position), plain(node.mesh.get_aabb().size)]
		var mats := []
		for s in node.mesh.get_surface_count():
			mats.append(material_data(node.get_active_material(s)))
		entry["materials"] = mats
	if node is AnimationPlayer:
		var anims := {}
		for lib_name in node.get_animation_library_list():
			for anim_name in node.get_animation_library(lib_name).get_animation_list():
				var anim: Animation = node.get_animation_library(lib_name).get_animation(anim_name)
				anims[anim_name] = animation_data(anim)
		entry["animations"] = anims
	out.append(entry)
	for child in node.get_children():
		dump(child, root, global, out)


func material_data(m: Material) -> Dictionary:
	# What glTF loses: custom shaders (with their parameters) and Godot's
	# blend modes, shading modes and emission settings.
	if m == null:
		return {}
	var out := {"class": m.get_class(), "path": m.resource_path, "name": m.resource_name}
	if m is ShaderMaterial:
		out["shader"] = m.shader.resource_path if m.shader else ""
		out["code"] = m.shader.code if m.shader else ""
		var params := {}
		for p in m.get_property_list():
			if p.name.begins_with("shader_parameter/"):
				var v = m.get(p.name)
				params[p.name.trim_prefix("shader_parameter/")] = v.resource_path if v is Texture2D else plain(v)
		out["params"] = params
	elif m is BaseMaterial3D:
		for key in ["transparency", "blend_mode", "shading_mode", "cull_mode", "no_depth_test", "emission_enabled", "emission", "emission_energy_multiplier", "emission_operator", "albedo_color", "vertex_color_use_as_albedo", "billboard_mode", "proximity_fade_enabled", "distance_fade_mode", "grow"]:
			out[key] = plain(m.get(key))
		for key in ["albedo_texture", "emission_texture"]:
			var t = m.get(key)
			out[key] = t.resource_path if t else ""
	return out


func animation_data(anim: Animation) -> Dictionary:
	var tracks := []
	for i in anim.get_track_count():
		var keys := []
		for k in anim.track_get_key_count(i):
			var value = null
			match anim.track_get_type(i):
				Animation.TYPE_VALUE, Animation.TYPE_POSITION_3D, Animation.TYPE_ROTATION_3D, Animation.TYPE_SCALE_3D:
					value = anim.track_get_key_value(i, k)
					value = [value.x, value.y, value.z, value.w] if value is Quaternion else plain(value)
				Animation.TYPE_METHOD:
					value = {"method": str(anim.method_track_get_name(i, k)), "args": str(anim.method_track_get_params(i, k))}
			keys.append({"time": anim.track_get_key_time(i, k), "value": value})
		tracks.append({"path": str(anim.track_get_path(i)), "type": anim.track_get_type(i), "interp": anim.track_get_interpolation_type(i), "keys": keys})
	return {"length": anim.length, "loop": anim.loop_mode, "tracks": tracks}


func export_meshes(name: String, root: Node) -> bool:
	# Bakes surface override materials into the meshes so the glTF carries
	# what Godot renders.
	bake_materials(root)
	var doc := GLTFDocument.new()
	var state := GLTFState.new()
	var err := doc.append_from_scene(root, state)
	if err != OK:
		printerr(name, ": append_from_scene failed: ", err)
		return false
	err = doc.write_to_filesystem(state, out_dir.path_join(name + ".glb"))
	if err != OK:
		printerr(name, ": write failed: ", err)
		return false
	return true


func bake_materials(node: Node) -> void:
	if node is MeshInstance3D and node.mesh is ArrayMesh:
		var overrides := false
		for s in node.mesh.get_surface_count():
			if node.get_surface_override_material(s) or node.material_override:
				overrides = true
		if overrides:
			var mesh: ArrayMesh = node.mesh.duplicate()
			for s in mesh.get_surface_count():
				var m: Material = node.material_override
				if m == null:
					m = node.get_surface_override_material(s)
				if m != null:
					mesh.surface_set_material(s, m)
			node.mesh = mesh
	for child in node.get_children():
		bake_materials(child)
