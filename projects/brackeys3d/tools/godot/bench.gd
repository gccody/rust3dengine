extends Node
# Engine comparison harness (not part of the upstream project).
#   -- --shot=<png>          save the player's view after 30 frames and quit
#   -- --bench=<frames>      fly a fixed camera path, print frame-time stats, quit

const PATH := [
	Vector3(9.4, 1.7, 25.9), Vector3(14.2, 1.7, 23.0), Vector3(14.2, 1.7, 18.0),
	Vector3(12.0, 2.2, 12.0), Vector3(10.0, 2.2, 6.0), Vector3(10.0, 2.2, 1.0),
	Vector3(3.0, 2.2, 0.0), Vector3(18.0, 2.2, 0.0), Vector3(19.0, 2.2, 10.0),
	Vector3(14.2, 1.7, 17.0), Vector3(14.2, 1.7, 23.0),
]
const WARMUP := 120

var mode := ""
var arg := ""
var frame := 0
var frames := 1200
var cam: Camera3D
var times: PackedFloat64Array = []
var last_us := 0
var start_us := 0
var pose := Vector4.ZERO

func _ready() -> void:
	for a in OS.get_cmdline_user_args():
		if a.begins_with("--shot="):
			mode = "shot"; arg = a.substr(7)
		elif a.begins_with("--pose="):
			var v := a.substr(7).split_floats(",")
			pose = Vector4(v[0], v[1], v[2], v[3])
		elif a.begins_with("--bench="):
			mode = "bench"; frames = int(a.substr(8))
	if mode == "":
		return
	print("startup_ms ", Time.get_ticks_msec())
	DisplayServer.window_set_vsync_mode(DisplayServer.VSYNC_DISABLED)
	if mode == "bench":
		await get_tree().process_frame
		var player := get_tree().current_scene.get_node("ProtoController")
		player.process_mode = Node.PROCESS_MODE_DISABLED
		cam = Camera3D.new()
		get_tree().current_scene.add_child(cam)
		cam.make_current()

func path_length() -> float:
	var total := 0.0
	for i in PATH.size():
		total += PATH[i].distance_to(PATH[(i + 1) % PATH.size()])
	return total

func point_at(s: float) -> Vector3:
	var total := path_length()
	s = fposmod(s, total)
	for i in PATH.size():
		var a: Vector3 = PATH[i]
		var b: Vector3 = PATH[(i + 1) % PATH.size()]
		var l := a.distance_to(b)
		if s <= l:
			return a.lerp(b, s / l)
		s -= l
	return PATH[0]

func _process(_dt: float) -> void:
	if mode == "":
		return
	frame += 1
	var now := Time.get_ticks_usec()
	if mode == "shot":
		if frame == 1 and pose != Vector4.ZERO:
			var player := get_tree().current_scene.get_node("ProtoController")
			player.global_position = Vector3(pose.x, pose.y, pose.z)
			player.rotation = Vector3(0, deg_to_rad(pose.w), 0)
			player.look_rotation.y = player.rotation.y
		if frame == 30:
			get_viewport().get_texture().get_image().save_png(arg)
			get_tree().quit()
		return
	if cam == null:
		return
	var t := float(frame % frames) / frames * path_length()
	cam.global_position = point_at(t)
	cam.look_at(point_at(t + 3.0), Vector3.UP)
	if frame > WARMUP and last_us != 0:
		times.append((now - last_us) / 1000.0)
	last_us = now
	if frame == WARMUP:
		start_us = now
	if frame >= WARMUP + frames:
		var sorted := times.duplicate()
		sorted.sort()
		var sum := 0.0
		for x in times:
			sum += x
		var avg := sum / times.size()
		print("BENCH godot frames=%d avg_ms=%.3f p50_ms=%.3f p95_ms=%.3f p99_ms=%.3f max_ms=%.3f fps=%.1f res=%s" % [
			times.size(), avg, sorted[int(sorted.size() * 0.5)], sorted[int(sorted.size() * 0.95)],
			sorted[int(sorted.size() * 0.99)], sorted[sorted.size() - 1], 1000.0 / avg,
			str(get_viewport().get_visible_rect().size)])
		get_tree().quit()
