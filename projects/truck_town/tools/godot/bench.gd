extends Node
## Benchmark autoload for Godot's Truck Town demo, the twin of
## scripts/bench.spk in the Ember port (see ../../README.md).
##
## With `-- --bench` it skips the car selection menu, loads the town in the
## day mood and plays four stages back to back, each for a fixed number of
## physics ticks: the minivan, the trailer truck and the tow truck driving
## the same loop of the town on an autopilot (bench_vehicle.gd, the demo's
## vehicle.gd with the input replaced), then `traffic`: many minivans on
## the loop at once. It prints one BENCH line per stage and quits.
##
## Timing follows projects/physics_tests/tools/godot/bench.gd: the physics
## step runs from the end of the scripts' _physics_process (a node with the
## highest priority) to the next tick's first _physics_process or the
## frame's first _process, whichever comes first (Godot's step, the vehicle
## updates and the flush of body states), the counterpart of Ember's
## physics.step_ms(). Script time runs from the first to the last
## _physics_process of a tick.

const BenchVehicle := preload("res://bench_vehicle.gd")
const STAGES := ["van", "trailer", "tow", "traffic"]
const SCENES := {
	"van": "res://vehicles/car_base.tscn",
	"trailer": "res://vehicles/trailer_truck.tscn",
	"tow": "res://vehicles/tow_truck.tscn",
	"traffic": "res://vehicles/car_base.tscn",
}

var ticks := 3600
var traffic := 64
var enabled := false
var trace := false
var only: PackedStringArray = []

var town: Node3D
var cars: Array[Node3D] = []
var stage_index := -1
var stage_ticks := 0
var steps: Array[float] = []
var scripts: Array[float] = []
var frames: Array[float] = []
var spawn_ms := 0.0
var distance := 0.0
var lead: VehicleBody3D
var lead_last := Vector3()

var _tick_start_usec := 0
var _scripts_done_usec := 0
var _frame_usec := 0


class TickStart extends Node:
	var bench: Node
	func _physics_process(_delta: float) -> void:
		bench._close_step()
		bench._tick_start_usec = Time.get_ticks_usec()


class TickEnd extends Node:
	var bench: Node
	func _physics_process(_delta: float) -> void:
		var now := Time.get_ticks_usec()
		bench.scripts.push_back(0.001 * (now - bench._tick_start_usec))
		bench._scripts_done_usec = now
		bench._tick()


class FrameStart extends Node:
	var bench: Node
	func _process(_delta: float) -> void:
		bench._close_step()
		bench._frame()


func _ready() -> void:
	for arg in OS.get_cmdline_user_args():
		if arg == "--bench":
			enabled = true
		elif arg.begins_with("--ticks="):
			ticks = int(arg.trim_prefix("--ticks="))
		elif arg.begins_with("--stages="):
			only = arg.trim_prefix("--stages=").split(",")
		elif arg == "--trace":
			trace = true
		elif arg.begins_with("--traffic="):
			traffic = int(arg.trim_prefix("--traffic="))
	if not enabled:
		return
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
	_start.call_deferred()


func _start() -> void:
	# Replace the car selection menu with the town, as car_select.gd does.
	get_tree().current_scene.queue_free()
	town = load("res://town/town_scene.tscn").instantiate()
	town.mood = town.Mood.DAY
	get_tree().root.add_child(town)
	_next_stage()


func _close_step() -> void:
	if _scripts_done_usec > 0:
		steps.push_back(0.001 * (Time.get_ticks_usec() - _scripts_done_usec))
		_scripts_done_usec = 0


func _frame() -> void:
	var now := Time.get_ticks_usec()
	if _frame_usec > 0 and stage_index >= 0:
		frames.push_back(0.001 * (now - _frame_usec))
	_frame_usec = now


func _tick() -> void:
	if stage_index < 0 or stage_index >= STAGES.size():
		return
	if is_instance_valid(lead):
		distance += lead.global_position.distance_to(lead_last)
		lead_last = lead.global_position
	stage_ticks += 1
	if trace and stage_ticks % 120 == 0 and is_instance_valid(lead):
		print("TRACE %s t=%d pos=%s speed=%.1f waypoint=%d" % [STAGES[stage_index], stage_ticks, lead.global_position, lead.linear_velocity.length(), lead.waypoint])
	if stage_ticks >= ticks:
		_report()
		_next_stage()


func _make_car(stage: String) -> Node3D:
	var car: Node3D = load(SCENES[stage]).instantiate()
	var body: VehicleBody3D = car.get_node("Body")
	body.set_script(BenchVehicle)
	return car


func _next_stage() -> void:
	for car in cars:
		car.queue_free()
	cars.clear()
	stage_index += 1
	while not only.is_empty() and stage_index < STAGES.size() and not only.has(STAGES[stage_index]):
		stage_index += 1
	if stage_index >= STAGES.size():
		get_tree().quit()
		return
	var stage: String = STAGES[stage_index]
	var t0 := Time.get_ticks_usec()
	var player := _make_car(stage)
	player.name = "car"
	town.setup(player, func() -> void: pass, false)
	cars.push_back(player)
	lead = player.get_node("Body")
	if stage == "traffic":
		_spawn_traffic(traffic - 1)
	spawn_ms = 0.001 * (Time.get_ticks_usec() - t0)
	lead_last = lead.global_position
	distance = 0.0
	stage_ticks = 0
	steps.clear()
	scripts.clear()
	frames.clear()


## Places `count` more minivans along the loop, evenly spaced, each heading
## for the next waypoint. Only the player's car keeps a camera.
func _spawn_traffic(count: int) -> void:
	var loop: Array = BenchVehicle.LOOP
	var lengths: Array[float] = []
	var total := 0.0
	for i in loop.size():
		var l: float = (loop[(i + 1) % loop.size()] - loop[i]).length()
		lengths.push_back(l)
		total += l
	var space := get_viewport().world_3d.direct_space_state
	for k in count:
		var along := total * float(k) / float(count)
		var seg := 0
		while along > lengths[seg]:
			along -= lengths[seg]
			seg += 1
		var a: Vector2 = loop[seg]
		var b: Vector2 = loop[(seg + 1) % loop.size()]
		var p := a + (b - a) * (along / lengths[seg])
		var hit := space.intersect_ray(PhysicsRayQueryParameters3D.create(Vector3(p.x, 40, p.y), Vector3(p.x, -20, p.y)))
		var y: float = hit.position.y if hit else 10.0
		var car := _make_car("traffic")
		var dir := (b - a).normalized()
		car.transform = Transform3D(Basis(Vector3.UP, atan2(dir.x, dir.y)), Vector3(p.x, y + 0.1, p.y))
		var body: VehicleBody3D = car.get_node("Body")
		body.waypoint = BenchVehicle.ENTRY.size() + seg + 1
		car.get_node("Body/CameraBase").queue_free()
		car.get_node("Body/AudioListener3D").queue_free()
		town.add_child(car)
		cars.push_back(car)


func average(a: Array[float]) -> float:
	var s := 0.0
	for x in a:
		s += x
	return s / maxf(1.0, a.size())


func _report() -> void:
	var s := steps.duplicate()
	s.sort()
	var f := frames.duplicate()
	f.sort()
	var p99: float = f[int(f.size() * 0.99)] if f.size() > 0 else 0.0
	print("BENCH godot stage=%s vehicles=%d ticks=%d step_avg_ms=%.3f step_p50_ms=%.3f step_max_ms=%.3f script_avg_ms=%.3f frame_avg_ms=%.3f frame_p99_ms=%.3f frames=%d spawn_ms=%.3f distance_m=%.1f" % [
		STAGES[stage_index], cars.size(), stage_ticks, average(steps), s[s.size() / 2], s[s.size() - 1],
		average(scripts), average(frames), p99, frames.size(), spawn_ms, distance])
