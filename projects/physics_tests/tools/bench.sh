#!/bin/sh
# Runs the physics benchmark in Godot (tools/godot/, the demo's Jolt
# settings) and in Ember (scenes/benchmark.scene.ron) on the GPU inside a
# private headless Wayland compositor (cage) and prints the BENCH lines of
# each run. Nothing appears on your desktop.
#
#   projects/physics_tests/tools/bench.sh <godot-binary> <upstream 3d/physics_tests dir> [runs]
#
# Needs: cage (wlroots, Vulkan renderer), a release ember-player
# (cargo build --release -p ember-runtime --bin ember-player) and Godot 4.7.
# Extra arguments for both engines' runners can be passed in BENCH_ARGS
# (for Godot: --ticks=N --grid=XxYxZ --test=N).
set -eu

GODOT=$(readlink -f "$1")
UPSTREAM=$(readlink -f "$2")
RUNS=${3:-3}
HERE=$(dirname "$(readlink -f "$0")")
PROJECT=$(dirname "$HERE")
ROOT=$(dirname "$(dirname "$PROJECT")")
PLAYER="$ROOT/target/release/ember-player"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

[ -x "$PLAYER" ] || { echo "build the player first: cargo build --release -p ember-runtime --bin ember-player"; exit 1; }
[ -f "$UPSTREAM/assets/robot_head/godot3_robot_head_collision.tres" ] || { echo "$UPSTREAM is not the demo's 3d/physics_tests"; exit 1; }

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
compositor() {
    WLR_BACKENDS=headless WLR_RENDERER=vulkan WLR_HEADLESS_OUTPUTS=1 WLR_LIBINPUT_NO_DEVICES=1 \
        timeout 900 cage -- "$@" || true
}

# Godot: the bench project plus the robot head collision of the demo.
mkdir "$TMP/godot"
cp "$HERE/godot/project.godot" "$HERE/godot/bench.gd" "$HERE/godot/bench.tscn" "$TMP/godot/"
cp "$UPSTREAM/assets/robot_head/godot3_robot_head_collision.tres" "$TMP/godot/"
"$GODOT" --headless --path "$TMP/godot" --editor --quit-after 2 > "$TMP/import.log" 2>&1 || true

# Ember: a copy of this project that starts in the benchmark scene, vsync off.
cp -r "$PROJECT" "$TMP/ember"
rm -rf "$TMP/ember/.ember"
sed -i 's|startup_scene: "scenes/main.scene.ron"|startup_scene: "scenes/benchmark.scene.ron"|; s|vsync: true|vsync: false|' \
    "$TMP/ember/ember.project.ron"

i=1
while [ "$i" -le "$RUNS" ]; do
    echo "run $i"
    compositor "$GODOT" --display-driver x11 --path "$TMP/godot" -- ${BENCH_ARGS:-} > "$TMP/godot.log" 2>&1
    grep -o "BENCH.*" "$TMP/godot.log" || { echo "godot run failed:"; tail -20 "$TMP/godot.log"; }
    compositor env -u WAYLAND_DISPLAY "$PLAYER" --project "$TMP/ember" > "$TMP/ember.log" 2>&1
    grep -o "BENCH.*" "$TMP/ember.log" || { echo "ember run failed:"; tail -20 "$TMP/ember.log"; }
    i=$((i + 1))
done
