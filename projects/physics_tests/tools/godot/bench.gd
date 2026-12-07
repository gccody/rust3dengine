extends Node3D
## Godot twin of projects/physics_tests/scripts/tests.spk in bench mode.
##
## Builds the demo's static scene (100 m triangle-mesh plane, the robot head
## collision) and plays the same stages with the same bodies, spawn points,
## random offsets (same LCG) and tick counts, printing one BENCH line per
## stage in the same format as the Ember script.
##
## The physics step is timed from the end of the scripts' _physics_process
## (a node with the highest priority) to the next tick's first
## _physics_process or the frame's first _process, whichever comes first:
## that is Godot's end_sync + step + flush of body states, the counterpart of
## Ember's physics.step_ms() (sync, step, write-back).

const SHAPES := ["box", "capsule", "cylinder", "convex", "sphere"]
const NAMES := ["", "contacts", "contact_islands", "broadphase"]
const CONTACT_SPAWNS := [Vector3(0.0, 7.06418, -1.24693)]
const ISLAND_SPAWNS := [
	Vector3(40.0, 7.0, -37.715), Vector3(40.0, 7.0, -19.7248), Vector3(21.4903, 7.0, -37.715),
	Vector3(21.4903, 7.0, -19.7248), Vector3(40.0, 7.0, 10.7172), Vector3(40.0, 7.0, 28.7073),
	Vector3(21.4903, 7.0, 10.7172), Vector3(21.4903, 7.0, 28.7073), Vector3(-19.8583, 7.0, 10.7172),
	Vector3(-19.8583, 7.0, 28.7073), Vector3(-38.368, 7.0, 10.7172), Vector3(-38.368, 7.0, 28.7073),
	Vector3(-19.8583, 7.0, -38.798), Vector3(-19.8583, 7.0, -20.8078), Vector3(-38.368, 7.0, -38.798),
	Vector3(-38.368, 7.0, -20.8078),
]
const COLORS := {
	"box": Color(0.93, 0.62, 0.22), "sphere": Color(0.3, 0.62, 0.93), "capsule": Color(0.42, 0.8, 0.38),
	"cylinder": Color(0.85, 0.36, 0.5), "convex": Color(0.72, 0.5, 0.92),
}
const CONVEX_POINTS := [Vector3(-0.7, 0, -0.7), Vector3(-0.3, 0, 0.8), Vector3(0.8, 0, -0.3), Vector3(0, -1, 0)]

var ticks_per_shape := 300
var grid := Vector3i(20, 20, 50)
var only_test := 0

var test := 1
var stage := ""
var stage_ticks := 0
var shape_index := 0
var seed_value := 12345
var bodies: Array[RigidBody3D] = []
var steps: Array[float] = []
var frames_ms: Array[float] = []
var stage_ms := 0.0
var step_ms := 0.0

var _scripts_done_usec := 0
var _meshes := {}
var _materials := {}
var _shapes := {}
var _plane: StaticBody3D
var _head: StaticBody3D


class TickStart extends Node:
	var bench: Node
	func _physics_process(_delta: float) -> void:
		bench._close_step()


class TickEnd extends Node:
	var bench: Node
	func _physics_process(_delta: float) -> void:
		bench._scripts_done_usec = Time.get_ticks_usec()


class FrameStart extends Node:
	var bench: Node
	func _process(_delta: float) -> void:
		bench._close_step()


func _ready() -> void:
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--ticks="):
			ticks_per_shape = int(arg.trim_prefix("--ticks="))
		elif arg.begins_with("--grid="):
			var p := arg.trim_prefix("--grid=").split("x")
			grid = Vector3i(int(p[0]), int(p[1]), int(p[2]))
		elif arg.begins_with("--test="):
			only_test = int(arg.trim_prefix("--test="))
	var first := TickStart.new()
	first.bench = self
	first.process_physics_priority = -1000000
	add_child(first)
	var last := TickEnd.new()
	last.bench = self
	last.process_physics_priority = 1000000
	add_child(last)
	var frame := FrameStart.new()
	frame.bench = self
	frame.process_priority = -1000000
	add_child(frame)
	_build_scene()
	_build_templates()
	start(only_test if only_test > 0 else 1)


func _close_step() -> void:
	if _scripts_done_usec > 0:
		step_ms = 0.001 * (Time.get_ticks_usec() - _scripts_done_usec)
		_scripts_done_usec = 0


func _build_scene() -> void:
	var env := WorldEnvironment.new()
	var e := Environment.new()
	e.background_mode = Environment.BG_SKY
	e.sky = Sky.new()
	e.sky.sky_material = ProceduralSkyMaterial.new()
	e.tonemap_mode = Environment.TONE_MAPPER_ACES
	e.ssao_enabled = true
	env.environment = e
	add_child(env)

	var sun := DirectionalLight3D.new()
	sun.transform = Transform3D(Basis(Quaternion(-0.461621, -0.329083, -0.146584, 0.810632)), Vector3(0, 30, 0))
	sun.shadow_enabled = true
	sun.directional_shadow_max_distance = 120.0
	add_child(sun)

	var cam := Camera3D.new()
	cam.transform = Transform3D(Basis(Quaternion(-0.24315, 0.0, 0.0, 0.969989)), Vector3(0, 20.4125, 41.0426))
	cam.fov = 75.0
	cam.near = 0.05
	cam.far = 4000.0
	add_child(cam)

	# tests/static_scene_plane.tscn: two triangles scaled by 50 on X and Z.
	var plane := ConcavePolygonShape3D.new()
	plane.set_faces(PackedVector3Array([
		Vector3(-50, 0, 50), Vector3(50, 0, -50), Vector3(50, 0, 50),
		Vector3(-50, 0, 50), Vector3(-50, 0, -50), Vector3(50, 0, -50)]))
	_plane = _add_static(plane, Transform3D.IDENTITY, Color(0.42, 0.45, 0.5))

	# tests/static_scene.tscn: the robot head's collision with its transform.
	var head: ConcavePolygonShape3D = load("res://godot3_robot_head_collision.tres")
	var xf := Transform3D(Basis(Vector3(10, 0, 0), Vector3(0, 8.66025, -5), Vector3(0, 5, 8.66025)), Vector3(0, -11.1389, 2.29332))
	_head = _add_static(head, xf, Color(0.55, 0.6, 0.68))


func _add_static(shape: ConcavePolygonShape3D, xf: Transform3D, color: Color) -> StaticBody3D:
	var body := StaticBody3D.new()
	body.transform = xf
	var col := CollisionShape3D.new()
	col.shape = shape
	body.add_child(col)
	var st := SurfaceTool.new()
	st.begin(Mesh.PRIMITIVE_TRIANGLES)
	for p in shape.get_faces():
		st.add_vertex(p)
	st.generate_normals()
	var mesh_instance := MeshInstance3D.new()
	mesh_instance.mesh = st.commit()
	var mat := StandardMaterial3D.new()
	mat.albedo_color = color
	mat.roughness = 0.8
	mesh_instance.material_override = mat
	body.add_child(mesh_instance)
	add_child(body)
	return body


func _build_templates() -> void:
	var box := BoxMesh.new()
	var sphere := SphereMesh.new()
	var capsule := CapsuleMesh.new()
	var cylinder := CylinderMesh.new()
	var st := SurfaceTool.new()
	st.begin(Mesh.PRIMITIVE_TRIANGLES)
	for skip in 4:
		var tri := []
		for i in 4:
			if i != skip:
				tri.push_back(CONVEX_POINTS[i])
		var centre := (CONVEX_POINTS[0] + CONVEX_POINTS[1] + CONVEX_POINTS[2] + CONVEX_POINTS[3]) / 4.0
		var n: Vector3 = (tri[1] - tri[0]).cross(tri[2] - tri[0])
		if n.dot(tri[0] - centre) > 0.0:
			tri = [tri[0], tri[2], tri[1]]  # Godot's front faces are clockwise
		for p in tri:
			st.add_vertex(p)
	st.generate_normals()
	_meshes = {"box": box, "sphere": sphere, "capsule": capsule, "cylinder": cylinder, "convex": st.commit()}
	var float_box := BoxMesh.new()
	float_box.size = Vector3(0.8, 0.8, 0.8)
	_meshes["box_float"] = float_box
	for key in COLORS:
		var mat := StandardMaterial3D.new()
		mat.albedo_color = COLORS[key]
		mat.roughness = 0.6
		_materials[key] = mat
	_materials["box_float"] = _materials["box"]
	var convex := ConvexPolygonShape3D.new()
	convex.points = PackedVector3Array(CONVEX_POINTS)
	var float_shape := BoxShape3D.new()
	float_shape.size = Vector3(0.8, 0.8, 0.8)
	_shapes = {"box": BoxShape3D.new(), "sphere": SphereShape3D.new(), "capsule": CapsuleShape3D.new(),
		"cylinder": CylinderShape3D.new(), "convex": convex, "box_float": float_shape}


func _make_body(kind: String, pos: Vector3) -> RigidBody3D:
	var body := RigidBody3D.new()
	body.position = pos
	if kind == "box_float":
		body.gravity_scale = 0.0
	var col := CollisionShape3D.new()
	# Like the demo: a new shape per body (Godot pays for bodies sharing one).
	col.shape = _shapes[kind].duplicate()
	body.add_child(col)
	var mesh := MeshInstance3D.new()
	mesh.mesh = _meshes[kind]
	mesh.material_override = _materials[kind]
	body.add_child(mesh)
	add_child(body)
	return body


func rand() -> float:
	seed_value = (seed_value * 1103515245 + 12345) % 2147483648
	return float(seed_value) / 2147483648.0


func clear_bodies() -> void:
	for b in bodies:
		remove_child(b)
		b.queue_free()
	bodies.clear()


func spawn_piles(shape: String, spawns: Array, count: int) -> void:
	for s: Vector3 in spawns:
		for i in count:
			var x := rand()
			var y := rand()
			var z := rand()
			bodies.push_back(_make_body(shape, s + Vector3(x, y, z) * 0.2))


func spawn_grid() -> void:
	var origin := -0.5 * Vector3(grid.x - 1, grid.y - 1, grid.z - 1)
	for x in grid.x:
		for y in grid.y:
			for z in grid.z:
				bodies.push_back(_make_body("box_float", origin + Vector3(x, y, z)))


## The contact tests use tests/static_scene.tscn (plane and robot head), the
## broadphase test no static geometry.
func _set_static_scene(t: int) -> void:
	for body: StaticBody3D in [_plane, _head]:
		var on := t != 3
		if on and body.get_parent() == null:
			add_child(body)
		elif not on and body.get_parent() != null:
			remove_child(body)


func start(t: int) -> void:
	clear_bodies()
	_set_static_scene(t)
	test = t
	seed_value = 12345
	shape_index = 0
	if t == 1 or t == 2:
		enter("spawn", 30)
	else:
		enter("grid", 30)


func enter(next: String, ticks: int) -> void:
	stage = next
	stage_ticks = ticks
	steps.clear()
	frames_ms.clear()


func measuring() -> bool:
	return stage in ["measure", "settle", "asleep", "moved", "removed"]


func report(label: String) -> void:
	if steps.is_empty():
		return
	var s := steps.duplicate()
	s.sort()
	var p95: float = s[mini(int(s.size() * 0.95), s.size() - 1)]
	var avg := 0.0
	for v in steps:
		avg += v
	avg /= steps.size()
	var favg := 0.0
	for v in frames_ms:
		favg += v
	favg /= maxi(frames_ms.size(), 1)
	print("BENCH godot test=%s bodies=%d ticks=%d step_avg_ms=%.3f step_p50_ms=%.3f step_p95_ms=%.3f step_max_ms=%.3f frame_avg_ms=%.3f stage_ms=%.3f" % [
		label, bodies.size() + (0 if test == 3 else 2), steps.size(), avg, s[s.size() / 2], p95, s[s.size() - 1], favg, stage_ms])


func _physics_process(_delta: float) -> void:
	if measuring():
		steps.push_back(step_ms)
	if stage_ticks > 0:
		stage_ticks -= 1
		return
	var shape: String = SHAPES[shape_index % SHAPES.size()]
	var t0 := Time.get_ticks_usec()
	match stage:
		"spawn":
			if test == 1:
				spawn_piles(shape, CONTACT_SPAWNS, 500)
			else:
				spawn_piles(shape, ISLAND_SPAWNS, 200)
			stage_ms = 0.001 * (Time.get_ticks_usec() - t0)
			enter("measure", ticks_per_shape)
		"measure":
			report("%s/%s" % [NAMES[test], shape])
			clear_bodies()
			stage_ms = 0.001 * (Time.get_ticks_usec() - t0)
			shape_index += 1
			if shape_index < SHAPES.size():
				enter("spawn", 30)
			else:
				next_test()
		"grid":
			spawn_grid()
			stage_ms = 0.001 * (Time.get_ticks_usec() - t0)
			enter("settle", 60)
		"settle":
			report("broadphase/add")
			# Two more seconds with every body asleep: what idle bodies cost.
			enter("asleep", 120)
		"asleep":
			report("broadphase/asleep")
			for b in bodies:
				b.position += Vector3(1, 1, 1)
			stage_ms = 0.001 * (Time.get_ticks_usec() - t0)
			enter("moved", 5)
		"moved":
			report("broadphase/move")
			clear_bodies()
			stage_ms = 0.001 * (Time.get_ticks_usec() - t0)
			enter("removed", 5)
		"removed":
			report("broadphase/remove")
			next_test()


func next_test() -> void:
	if only_test == 0 and test < 3:
		start(test + 1)
	else:
		enter("done", 0)
		get_tree().quit()


func _process(delta: float) -> void:
	if measuring():
		frames_ms.push_back(delta * 1000.0)
