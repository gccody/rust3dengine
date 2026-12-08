extends "res://vehicles/vehicle.gd"
## vehicles/vehicle.gd with an autopilot instead of the player's input, for
## the benchmark (tools/godot/bench.gd). The driving model is vehicle.gd's:
## the same engine force curve, steering speed, engine sound pitch and
## impact sound; only where the throttle, brake and steering come from
## differs. scripts/vehicle.spk of the Ember port drives the same way.

const LOOP := [
	Vector2(-5, 14.6), Vector2(-25, 14.6), Vector2(-33, 15.5), Vector2(-39.5, 8),
	Vector2(-39.5, -8), Vector2(-37, -15), Vector2(-32, -18.7), Vector2(-24, -20.3),
	Vector2(-19.6, -22.9), Vector2(-13.3, -25.2), Vector2(-7, -27.1), Vector2(0, -27.5),
	Vector2(3, -26), Vector2(3.5, -20), Vector2(2, -12), Vector2(4, -6), Vector2(9, -5.5), Vector2(12.8, -4.5),
	Vector2(13.6, -1), Vector2(13.9, 4), Vector2(13.9, 14.6),
]
const ENTRY := [Vector2(28, 14.6), Vector2(14, 14.6)]

## Index into ENTRY + LOOP of the end of the route segment being driven.
var waypoint := 0
## Where the car started (the start of the first segment).
var origin := Vector2()
## Seconds spent pushing without moving, and seconds left reversing out.
var stuck := 0.0
var unstick := 0.0


func _ready() -> void:
	# No turbo meter: the autopilot never boosts. A VehicleBody3D that falls
	# asleep ignores its engine force, so the autopilot keeps it awake (the
	# Ember port wakes a driven vehicle by itself).
	can_sleep = false
	origin = Vector2(global_position.x, global_position.z)


## Route point `i`: the start, then ENTRY, then LOOP forever.
func point(i: int) -> Vector2:
	if i < 0:
		return origin
	if i < ENTRY.size():
		return ENTRY[i]
	return LOOP[(i - ENTRY.size()) % LOOP.size()]


func _physics_process(delta: float) -> void:
	# Autopilot (pure pursuit): steer at a point 5 m ahead along the route,
	# slow down for sharp turns and before corners.
	var here := Vector2(global_position.x, global_position.z)
	var a := point(waypoint - 1)
	var b := point(waypoint)
	var ab := b - a
	var t := clampf((here - a).dot(ab) / maxf(ab.length_squared(), 0.001), 0.0, 1.0)
	if t >= 1.0 or here.distance_to(b) < 3.0:
		waypoint += 1
		a = b
		b = point(waypoint)
		ab = b - a
		t = clampf((here - a).dot(ab) / maxf(ab.length_squared(), 0.001), 0.0, 1.0)
	var along := a + ab * t
	var remaining := along.distance_to(b)
	var next_dir := (point(waypoint + 1) - b).normalized()
	var aim := along + ab.normalized() * 5.0
	if remaining < 5.0:
		aim = b + next_dir * (5.0 - remaining)
	var to := aim - here
	var fwd := global_transform.basis.z
	var cross := fwd.z * to.x - fwd.x * to.y
	var dot := fwd.x * to.x + fwd.z * to.y
	var angle := atan2(cross, dot)
	var corner := absf(ab.normalized().angle_to(next_dir))
	var speed := linear_velocity.length()
	# Slower when off the line, so a swinging load cannot push the car off.
	var off_line := here.distance_to(along)
	var wanted := 12.0 - 8.0 * minf(absf(angle), 1.0) - 2.0 * off_line
	if remaining < 12.0:
		wanted = minf(wanted, 12.0 - 7.0 * corner)
	wanted = maxf(wanted, 3.0)
	var throttle := clampf((wanted - speed) * 0.5, 0.0, 1.0)
	var braking := clampf((speed - wanted - 2.0) * 0.5, 0.0, 1.0)
	var steer := clampf(angle * 1.5, -1.0, 1.0)
	# Wedged against something: back out with the wheels turned the other way.
	stuck = stuck + delta if speed < 0.5 and throttle > 0.0 and unstick <= 0.0 else 0.0
	if stuck > 2.0:
		unstick = 1.5
		stuck = 0.0
	if unstick > 0.0:
		unstick -= delta
		throttle = 0.0
		braking = 1.0
		steer = -signf(angle)

	_steer_target = steer
	_steer_target *= STEER_LIMIT

	desired_engine_pitch = 0.05 + linear_velocity.length() / (engine_force_value * 0.5)
	$EngineSound.pitch_scale = lerpf($EngineSound.pitch_scale, desired_engine_pitch, 0.2)

	if absf(linear_velocity.length() - previous_speed) > 1.0:
		$ImpactSound.play()

	constant_force = Vector3()

	if throttle > 0.0:
		if speed < 5.0 and not is_zero_approx(speed):
			engine_force = clampf(engine_force_value * 5.0 / speed, 0.0, 100.0)
		else:
			engine_force = engine_force_value
		engine_force *= throttle
	else:
		engine_force = 0.0

	if braking > 0.0:
		if speed < 5.0 and not is_zero_approx(speed):
			engine_force = -clampf(engine_force_value * 5.0 / speed, 0.0, 100.0)
		else:
			engine_force = -engine_force_value
		engine_force *= braking

	steering = move_toward(steering, _steer_target, STEER_SPEED * delta)

	previous_speed = linear_velocity.length()
