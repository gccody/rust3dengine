extends Node
## Benchmark and reference-shot autoload for Godot's TPS demo, the twin of
## scripts/bench.spk and scripts/view_camera.spk in the Ember port (see
## ../../README.md). tools/bench.sh adds it to a copy of the demo.
##
##   -- --view=<dir>   load the level, put a camera at each of the six
##                     points of view_camera.spk, let lighting settle and
##                     write <dir>/godot_<n>.png, then quit;
##   -- --bench[=N]    fly a camera around the loop of those six views
##                     (scripts/bench.spk in the port), one step per
##                     frame, and after 180 warm-up frames print the times
##                     of N frames (default 1800) as one BENCH line.
##
## Both skip the menu: the level is loaded straight into main.gd's scene
## slot with the demo's default settings (menu/settings.gd), windowed at
## 1280x720 with vsync off.

const POINTS := [
	Vector3(64.8, 1.0, 84.0), Vector3(60.0, 1.5, 40.0), Vector3(40.0, -2.0, 10.0),
	Vector3(10.0, -8.0, 20.0), Vector3(-10.0, -8.0, -10.0), Vector3(30.0, 5.0, -40.0),
]
const TARGETS := [
	Vector3(64.8, -1.0, 60.0), Vector3(50.0, -4.0, 20.0), Vector3(20.0, -10.0, 15.0),
	Vector3(0.0, -10.0, 0.0), Vector3(10.0, -8.0, -20.0), Vector3(60.0, -5.0, -20.0),
]
const SETTLE_FRAMES := 90
const WARMUP := 180
const BUCKETS := 10000

var view_dir := ""
var env_off: PackedStringArray = []
var bench := false
var level: Node3D
var camera: Camera3D
var shot := -1
var wait := 0
var bench_frames := 1800
var frame := 0
var total_ms := 0.0
var max_ms := 0.0
var counts := PackedInt32Array()


func _ready() -> void:
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--view="):
			view_dir = arg.trim_prefix("--view=")
		elif arg.begins_with("--env-off="):
			# Comma-separated Environment toggles to switch off (fog,
			# volumetric_fog, ssao, glow, sdfgi): for calibrating the port.
			env_off = arg.trim_prefix("--env-off=").split(",")
		elif arg.begins_with("--bench"):
			bench = true
			if arg.begins_with("--bench="):
				bench_frames = int(arg.trim_prefix("--bench="))
	if view_dir == "" and not bench:
		set_process(false)
		return
	Settings.config_file.set_value("video", "display_mode", Window.MODE_WINDOWED)
	Settings.config_file.set_value("video", "vsync", DisplayServer.VSYNC_DISABLED)
	get_window().mode = Window.MODE_WINDOWED
	get_window().size = Vector2i(1280, 720)
	DisplayServer.window_set_vsync_mode(DisplayServer.VSYNC_DISABLED)
	call_deferred("_load_level")


func _load_level() -> void:
	var main: Node = get_tree().current_scene
	main.change_scene_to_packed(load("res://level/level.tscn"))
	level = main.get_child(0)
	get_window().mode = Window.MODE_WINDOWED
	get_window().size = Vector2i(1280, 720)
	var env: Environment = level.get_node("WorldEnvironment").environment
	for key in env_off:
		env.set(key + "_enabled", false)
	camera = Camera3D.new()
	camera.fov = 70.0
	camera.near = 0.05
	camera.far = 400.0
	level.add_child(camera)
	if view_dir != "":
		shot = 0
		wait = SETTLE_FRAMES * 2
	else:
		counts.resize(BUCKETS)
		counts.fill(0)


func along(list: Array, u: float) -> Vector3:
	var n := list.size()
	var x := u * n
	var i := int(floorf(x)) % n
	var t := x - floorf(x)
	return list[i].lerp(list[(i + 1) % n], t)


func percentile(p: float) -> float:
	var target := int(bench_frames * p)
	var seen := 0
	for i in BUCKETS:
		seen += counts[i]
		if seen > target:
			return i * 0.01
	return BUCKETS * 0.01


func _bench_step(delta: float) -> void:
	frame += 1
	var u := float(frame % bench_frames) / bench_frames
	camera.make_current()
	camera.global_position = along(POINTS, u)
	camera.look_at(along(TARGETS, u))
	if frame > WARMUP + 1:
		var ms := delta * 1000.0
		total_ms += ms
		max_ms = maxf(max_ms, ms)
		counts[mini(int(ms * 100.0), BUCKETS - 1)] += 1
	if frame >= WARMUP + 1 + bench_frames:
		var avg := total_ms / bench_frames
		print("BENCH godot frames=%d avg_ms=%.3f p50_ms=%.3f p95_ms=%.3f p99_ms=%.3f max_ms=%.3f fps=%.1f res=%dx%d" % [
			bench_frames, avg, percentile(0.5), percentile(0.95), percentile(0.99), max_ms,
			1000.0 / avg, get_viewport().size.x, get_viewport().size.y])
		get_tree().quit()


func _process(delta: float) -> void:
	if bench and camera != null:
		_bench_step(delta)
		return
	if shot < 0:
		return
	if shot >= POINTS.size():
		get_tree().quit()
		return
	camera.make_current()
	camera.global_position = POINTS[shot]
	camera.look_at(TARGETS[shot])
	wait -= 1
	if wait > 0:
		return
	var image := get_viewport().get_texture().get_image()
	DirAccess.make_dir_recursive_absolute(view_dir)
	image.save_png(view_dir.path_join("godot_%d.png" % shot))
	print("SHOT ", shot)
	shot += 1
	wait = SETTLE_FRAMES
